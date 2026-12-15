// SPDX-License-Identifier: MIT OR Apache-2.0
package io.radbyte.launcher;

import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.nio.file.AtomicMoveNotSupportedException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.nio.file.StandardCopyOption;
import java.nio.file.attribute.PosixFilePermission;
import java.security.KeyFactory;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.security.PublicKey;
import java.security.Signature;
import java.security.SignatureException;
import java.security.spec.X509EncodedKeySpec;
import java.util.ArrayList;
import java.util.EnumSet;
import java.util.HashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Properties;
import java.util.Set;
import java.util.jar.Manifest;

/**
 * RadByte starter jar (spec CLEAN_ROOM_26_3_SPEC section 7.3 R-D4).
 *
 * <p>This jar intentionally contains no native binary (budget: under 50 KiB).
 * On first run it downloads the matching {@code rad-server} release asset and
 * the {@code SHA256S} manifest from GitHub Releases (RadByte0/RadByte),
 * verifies the asset SHA-256 against the manifest (and, when an Ed25519
 * public key is configured, verifies {@code SHA256S.sig} over the manifest),
 * caches the binary under {@code .radbyte/bin/<tag>/} in the working
 * directory, and execs it inheriting stdin/stdout/stderr.</p>
 *
 * <p>Source-compatible with Java 8. The Ed25519 check uses only Java 8 API
 * surface ({@link Signature}, {@link KeyFactory}) but the {@code Ed25519}
 * algorithm itself requires a Java 15+ runtime; see README.md.</p>
 */
public final class Main {

    private static final String RELEASES_BASE =
        "https://github.com/RadByte0/RadByte/releases/download/";
    /** Fallback when neither launcher.properties nor MANIFEST.MF carries a version. */
    private static final String DEFAULT_VERSION = "0.17.3";
    private static final int CONNECT_TIMEOUT_MS = 15000;
    private static final int READ_TIMEOUT_MS = 60000;
    private static final int MANIFEST_LIMIT = 1024 * 1024;
    private static final int SIG_LIMIT = 1024;
    private static final char[] HEX = "0123456789abcdef".toCharArray();

    private Main() {
    }

    /** Launcher-level failure carrying the process exit code to use. */
    private static final class LauncherException extends Exception {
        private static final long serialVersionUID = 1L;
        final int exitCode;

        LauncherException(String message) {
            this(message, 1);
        }

        LauncherException(String message, int exitCode) {
            super(message);
            this.exitCode = exitCode;
        }
    }

    public static void main(String[] args) {
        List<String> forward = new ArrayList<String>();
        String argVersion = null;
        boolean help = false;
        try {
            for (int i = 0; i < args.length; i++) {
                String a = args[i];
                if ("--radbyte-help".equals(a) || "--help".equals(a) || "-h".equals(a)) {
                    help = true;
                } else if ("--radbyte-version".equals(a)) {
                    if (i + 1 >= args.length) {
                        throw new LauncherException(
                            "--radbyte-version requires a value, e.g. --radbyte-version=v0.17.3", 2);
                    }
                    argVersion = args[++i];
                } else if (a.startsWith("--radbyte-version=")) {
                    argVersion = a.substring("--radbyte-version=".length());
                } else if ("nogui".equals(a)) {
                    // Panels (vanilla server.jar convention) pass `nogui`; the
                    // native server is always console-only, so strip it.
                } else {
                    forward.add(a);
                }
            }
        } catch (LauncherException e) {
            System.err.println("radbyte-launcher: error: " + e.getMessage());
            System.exit(e.exitCode);
            return;
        }

        if (help) {
            printHelp(argVersion);
            return; // exit 0, no download (smoke-test path)
        }

        try {
            int rc = run(argVersion, forward);
            System.exit(rc);
        } catch (LauncherException e) {
            System.err.println("radbyte-launcher: error: " + e.getMessage());
            System.exit(e.exitCode);
        }
    }

    private static int run(String argVersion, List<String> forward) throws LauncherException {
        String tag = normalizeTag(resolveVersion(argVersion));
        byte[] pubkey = resolvePubkey();

        List<String> candidates = candidateAssets();

        Path cwd = Paths.get(System.getProperty("user.dir"));
        Path cacheDir = cwd.resolve(".radbyte").resolve("bin").resolve(tag);
        try {
            Files.createDirectories(cacheDir);
        } catch (IOException e) {
            throw new LauncherException("cannot create cache directory " + cacheDir
                + " (" + e.getMessage() + "). The launcher needs a writable server directory.");
        }

        byte[] manifestBytes = loadManifest(tag, cacheDir, pubkey);
        Map<String, String> hashes = parseManifest(new String(manifestBytes, StandardCharsets.UTF_8));

        String asset = null;
        String expected = null;
        for (String c : candidates) {
            String h = hashes.get(c);
            if (h != null) {
                asset = c;
                expected = h;
                break;
            }
        }
        if (asset == null) {
            throw new LauncherException("release " + tag + " has no asset for this platform; tried "
                + candidates + " (SHA256S entries: " + hashes.keySet() + "). "
                + "Check the pinned version or your OS/arch.");
        }

        Path binary = cacheDir.resolve(asset);
        boolean reusable = false;
        if (Files.isRegularFile(binary)) {
            try {
                reusable = expected.equals(sha256Hex(binary));
            } catch (IOException e) {
                reusable = false;
            }
        }
        if (reusable) {
            System.out.println("[radbyte-launcher] using cached " + asset + " for " + tag
                + " (sha256 verified against SHA256S)");
        } else {
            System.out.println("[radbyte-launcher] downloading " + asset + " for " + tag + " ...");
            downloadAsset(tag, asset, expected, cacheDir, binary);
            System.out.println("[radbyte-launcher] downloaded and sha256-verified " + asset);
        }
        makeExecutable(binary);

        List<String> cmd = new ArrayList<String>();
        cmd.add(binary.toAbsolutePath().toString());
        cmd.addAll(forward);

        Process child;
        try {
            child = new ProcessBuilder(cmd).inheritIO().start();
        } catch (IOException e) {
            throw new LauncherException("cannot execute " + binary + " (" + e + "). "
                + "Most likely causes: the server directory is mounted noexec, the filesystem "
                + "does not allow executables, or the binary is for the wrong OS/arch. "
                + "Move the server (including .radbyte/) to a local exec-allowed directory, "
                + "e.g. mount -o remount,exec or a folder under your home directory, then retry.",
                126);
        }

        final Process running = child;
        Runtime.getRuntime().addShutdownHook(new Thread(new Runnable() {
            @Override
            public void run() {
                // JVM SIGTERM/SIGINT land here via shutdown hooks; destroy()
                // sends SIGTERM on POSIX so the server can save and exit.
                try {
                    if (running.isAlive()) {
                        running.destroy();
                    }
                } catch (Exception ignored) {
                    // best effort during shutdown
                }
            }
        }));

        try {
            return child.waitFor();
        } catch (InterruptedException e) {
            child.destroy();
            Thread.currentThread().interrupt();
            return 130;
        }
    }

    // ------------------------------------------------------------------
    // Version / pubkey resolution
    // ------------------------------------------------------------------

    private static String resolveVersion(String argVersion) throws LauncherException {
        String v = firstNonEmpty(
            argVersion,
            System.getenv("RADBYTE_VERSION"),
            loadJarProperties().getProperty("radbyte.version"),
            loadManifestAttributes().getValue("Radbyte-Version"),
            DEFAULT_VERSION);
        return v.trim();
    }

    private static byte[] resolvePubkey() throws LauncherException {
        String hex = firstNonEmpty(
            System.getProperty("radbyte.sig.pubkey"),
            System.getenv("RADBYTE_SIG_PUBKEY"),
            loadJarProperties().getProperty("radbyte.sig.pubkey"),
            loadManifestAttributes().getValue("Radbyte-Sig-Pubkey"));
        if (hex == null) {
            System.out.println("[radbyte-launcher] notice: no Ed25519 pubkey configured; "
                + "verifying SHA-256 checksums only (see README, R-G8).");
            return null;
        }
        byte[] key = parseHex32(hex.trim(), "radbyte.sig.pubkey");
        return key;
    }

    private static String firstNonEmpty(String... values) {
        for (String v : values) {
            if (v != null && !v.trim().isEmpty()) {
                return v;
            }
        }
        return null;
    }

    private static String normalizeTag(String version) throws LauncherException {
        String v = version.trim();
        if (v.startsWith("v") || v.startsWith("V")) {
            v = v.substring(1);
        }
        if (v.isEmpty() || v.contains("/") || v.contains("\\") || v.contains("..")
            || !v.matches("[A-Za-z0-9._-]+")) {
            throw new LauncherException("invalid version/tag '" + version
                + "' (expected e.g. 0.17.3 or v0.17.3)");
        }
        return "v" + v;
    }

    private static Properties loadJarProperties() {
        Properties p = new Properties();
        InputStream in = Main.class.getResourceAsStream("/launcher.properties");
        if (in != null) {
            try {
                p.load(in);
            } catch (IOException ignored) {
                // fall through with empty properties
            } finally {
                try {
                    in.close();
                } catch (IOException ignored) {
                    // ignore
                }
            }
        }
        return p;
    }

    private static java.util.jar.Attributes loadManifestAttributes() {
        InputStream in = Main.class.getResourceAsStream("/META-INF/MANIFEST.MF");
        if (in == null) {
            return new java.util.jar.Attributes();
        }
        try {
            Manifest m = new Manifest(in);
            return m.getMainAttributes();
        } catch (IOException e) {
            return new java.util.jar.Attributes();
        } finally {
            try {
                in.close();
            } catch (IOException ignored) {
                // ignore
            }
        }
    }

    // ------------------------------------------------------------------
    // Platform detection
    // ------------------------------------------------------------------

    /** Candidate release asset names in preference order for this OS/arch. */
    private static List<String> candidateAssets() throws LauncherException {
        String os = System.getProperty("os.name", "").toLowerCase(Locale.ROOT);
        String archRaw = System.getProperty("os.arch", "");
        String arch = archRaw.toLowerCase(Locale.ROOT);

        String a;
        if (arch.equals("amd64") || arch.equals("x86_64") || arch.equals("x86")
            || arch.equals("i386") || arch.equals("i686")) {
            a = "x86_64";
        } else if (arch.equals("aarch64") || arch.equals("arm64")) {
            a = "aarch64";
        } else {
            throw unsupported(os, archRaw);
        }

        List<String> out = new ArrayList<String>();
        if (os.contains("win")) {
            out.add("rad-server-" + a + "-pc-windows-msvc.exe");
        } else if (os.contains("mac") || os.contains("darwin")) {
            out.add("rad-server-" + a + "-apple-darwin");
        } else if (os.contains("linux")) {
            out.add("rad-server-" + a + "-unknown-linux-gnu");
            out.add("rad-server-" + a + "-unknown-linux-musl");
        } else {
            throw unsupported(os, archRaw);
        }
        return out;
    }

    private static LauncherException unsupported(String os, String arch) {
        return new LauncherException("unsupported OS/arch: os.name='" + os + "' os.arch='" + arch
            + "'. Supported: Windows, macOS and Linux on x86_64 or aarch64/arm64. "
            + "On other platforms (e.g. 32-bit, FreeBSD, Android) run the native "
            + "rad-server binary for your platform instead of this jar.");
    }

    // ------------------------------------------------------------------
    // Manifest (SHA256S) handling
    // ------------------------------------------------------------------

    /**
     * Returns manifest bytes: freshly downloaded and (when a pubkey is
     * configured) signature-verified when the network allows; falls back to
     * the cached copy only if its hash/signature still verify.
     */
    private static byte[] loadManifest(String tag, Path cacheDir, byte[] pubkey)
        throws LauncherException {
        String base = RELEASES_BASE + tag + "/";
        Path cachedManifest = cacheDir.resolve("SHA256S");
        Path cachedSig = cacheDir.resolve("SHA256S.sig");
        try {
            byte[] fresh = downloadBytes(base + "SHA256S", MANIFEST_LIMIT);
            if (pubkey != null) {
                byte[] sig = downloadBytes(base + "SHA256S.sig", SIG_LIMIT);
                verifyManifestSignature(pubkey, fresh, sig, "downloaded SHA256S");
                // Persist only after successful verification.
                writeBytes(cachedSig, sig);
            }
            writeBytes(cachedManifest, fresh);
            return fresh;
        } catch (IOException e) {
            // Offline / network failure: reuse cache only if still verifiable.
            try {
                if (Files.isRegularFile(cachedManifest)) {
                    byte[] cached = Files.readAllBytes(cachedManifest);
                    if (pubkey != null) {
                        if (!Files.isRegularFile(cachedSig)) {
                            throw new LauncherException("network error fetching SHA256S (" + e
                                + ") and no cached SHA256S.sig to verify the cached manifest; "
                                + "refusing to run unverified. Reconnect once, then retry.");
                        }
                        verifyManifestSignature(pubkey, cached,
                            Files.readAllBytes(cachedSig), "cached SHA256S");
                    }
                    System.out.println("[radbyte-launcher] warning: network unavailable (" + e
                        + "); reusing cached SHA256S manifest.");
                    return cached;
                }
            } catch (IOException cacheError) {
                throw new LauncherException("cannot fetch SHA256S for " + tag + " (" + e
                    + ") and the cached copy is unreadable (" + cacheError + ")");
            }
            throw new LauncherException("cannot fetch SHA256S for " + tag + " (" + e + "). "
                + "First run needs network access to GitHub Releases; check connectivity/proxy.");
        }
    }

    private static void verifyManifestSignature(byte[] pubkey, byte[] manifest, byte[] sig,
            String what) throws LauncherException {
        if (sig.length != 64) {
            throw new LauncherException("Ed25519 verification FAILED for " + what
                + ": signature must be exactly 64 bytes, got " + sig.length);
        }
        boolean ok;
        try {
            ok = verifyEd25519(pubkey, manifest, sig);
        } catch (NoSuchAlgorithmException e) {
            // Ed25519 needs a Java 15+ runtime. Fail closed when a pubkey is
            // configured rather than silently downgrading to checksum-only.
            throw new LauncherException("Ed25519 verification unavailable on this JRE (" + e
                + "). A pubkey is configured, so refusing to continue unverified; "
                + "run with Java 15+ (any Java 21 LTS works) or remove the pubkey "
                + "to fall back to checksum-only mode.");
        } catch (SignatureFailure e) {
            throw new LauncherException("Ed25519 verification FAILED for " + what + ": "
                + e.getMessage());
        }
        if (!ok) {
            throw new LauncherException("Ed25519 verification FAILED for " + what
                + " against the configured pubkey; refusing to run.");
        }
        System.out.println("[radbyte-launcher] Ed25519 signature OK for " + what);
    }

    private static final class SignatureFailure extends Exception {
        private static final long serialVersionUID = 1L;

        SignatureFailure(String m) {
            super(m);
        }
    }

    /**
     * JDK-only Ed25519 verification. Uses Java 8 API surface; the algorithm
     * itself is provided by Java 15+. The 32-byte raw public key (the format
     * printed by {@code rad-tools release keygen}) is wrapped in the RFC 8410
     * SubjectPublicKeyInfo prefix for Ed25519.
     */
    private static boolean verifyEd25519(byte[] pub32, byte[] message, byte[] sig64)
            throws NoSuchAlgorithmException, SignatureFailure {
        // DER SubjectPublicKeyInfo prefix for Ed25519 (RFC 8410), hex 302a300506032b6570032100.
        byte[] prefix = new byte[] {
            0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00
        };
        byte[] spki = new byte[prefix.length + pub32.length];
        System.arraycopy(prefix, 0, spki, 0, prefix.length);
        System.arraycopy(pub32, 0, spki, prefix.length, pub32.length);
        try {
            PublicKey key = KeyFactory.getInstance("Ed25519")
                .generatePublic(new X509EncodedKeySpec(spki));
            Signature s = Signature.getInstance("Ed25519");
            s.initVerify(key);
            s.update(message);
            return s.verify(sig64);
        } catch (SignatureException e) {
            throw new SignatureFailure(e.getMessage());
        } catch (Exception e) {
            // InvalidKeySpecException etc.: treat as a verification failure,
            // except NoSuchAlgorithmException which the caller handles.
            if (e instanceof NoSuchAlgorithmException) {
                throw (NoSuchAlgorithmException) e;
            }
            throw new SignatureFailure(e.toString());
        }
    }

    /** Parses {@code <64hex>  <filename>} lines (sha256sum format). */
    private static Map<String, String> parseManifest(String text) throws LauncherException {
        Map<String, String> map = new HashMap<String, String>();
        String[] lines = text.split("\n");
        for (String line : lines) {
            String t = line.trim();
            if (t.isEmpty() || t.startsWith("#")) {
                continue;
            }
            String[] parts = t.split("\\s+");
            if (parts.length < 2) {
                continue;
            }
            String hash = parts[0].toLowerCase(Locale.ROOT);
            String name = parts[1];
            if (name.startsWith("*")) {
                name = name.substring(1);
            }
            if (name.startsWith("./")) {
                name = name.substring(2);
            }
            if (hash.length() == 64) {
                map.put(name, hash);
            }
        }
        if (map.isEmpty()) {
            throw new LauncherException("SHA256S manifest parsed to zero entries; refusing to run.");
        }
        return map;
    }

    // ------------------------------------------------------------------
    // Download helpers
    // ------------------------------------------------------------------

    private static HttpURLConnection open(String url) throws IOException {
        HttpURLConnection c = (HttpURLConnection) new URL(url).openConnection();
        c.setRequestMethod("GET");
        c.setInstanceFollowRedirects(true);
        c.setConnectTimeout(CONNECT_TIMEOUT_MS);
        c.setReadTimeout(READ_TIMEOUT_MS);
        c.setRequestProperty("User-Agent", "RadByte-Launcher (java "
            + System.getProperty("java.version", "?") + ")");
        c.setRequestProperty("Accept", "*/*");
        return c;
    }

    private static byte[] downloadBytes(String url, int limit) throws IOException {
        HttpURLConnection c = open(url);
        int code = c.getResponseCode();
        if (code != HttpURLConnection.HTTP_OK) {
            c.disconnect();
            throw new IOException("HTTP " + code + " for " + url);
        }
        InputStream in = c.getInputStream();
        try {
            return readAll(in, limit);
        } finally {
            in.close();
            c.disconnect();
        }
    }

    private static byte[] readAll(InputStream in, int limit) throws IOException {
        java.io.ByteArrayOutputStream bos = new java.io.ByteArrayOutputStream();
        byte[] buf = new byte[8192];
        int n;
        int total = 0;
        while ((n = in.read(buf)) != -1) {
            total += n;
            if (total > limit) {
                throw new IOException("response exceeds " + limit + " bytes");
            }
            bos.write(buf, 0, n);
        }
        return bos.toByteArray();
    }

    private static void downloadAsset(String tag, String asset, String expectedHash,
            Path cacheDir, Path binary) throws LauncherException {
        String url = RELEASES_BASE + tag + "/" + asset;
        Path tmp = cacheDir.resolve(asset + ".part");
        HttpURLConnection c = null;
        try {
            c = open(url);
            int code = c.getResponseCode();
            if (code != HttpURLConnection.HTTP_OK) {
                throw new LauncherException("HTTP " + code + " downloading " + url
                    + " (does release " + tag + " exist for this platform?)");
            }
            MessageDigest md = MessageDigest.getInstance("SHA-256");
            InputStream in = c.getInputStream();
            OutputStream out = new FileOutputStream(tmp.toFile());
            try {
                byte[] buf = new byte[64 * 1024];
                int n;
                while ((n = in.read(buf)) != -1) {
                    md.update(buf, 0, n);
                    out.write(buf, 0, n);
                }
            } finally {
                out.close();
                in.close();
            }
            String actual = toHex(md.digest());
            if (!expectedHash.equals(actual)) {
                Files.deleteIfExists(tmp);
                throw new LauncherException("SHA-256 mismatch for " + asset + ": expected "
                    + expectedHash + " but got " + actual + "; refusing to run. "
                    + "The download may be corrupted or tampered with; retry or report it.");
            }
        } catch (LauncherException e) {
            deleteQuietly(tmp);
            throw e;
        } catch (IOException e) {
            deleteQuietly(tmp);
            throw new LauncherException("download failed for " + url + " (" + e + ")");
        } catch (NoSuchAlgorithmException e) {
            deleteQuietly(tmp);
            throw new LauncherException("SHA-256 unavailable in this JRE: " + e);
        } finally {
            if (c != null) {
                c.disconnect();
            }
        }
        try {
            try {
                Files.move(tmp, binary, StandardCopyOption.ATOMIC_MOVE,
                    StandardCopyOption.REPLACE_EXISTING);
            } catch (AtomicMoveNotSupportedException e) {
                Files.move(tmp, binary, StandardCopyOption.REPLACE_EXISTING);
            }
        } catch (IOException e) {
            deleteQuietly(tmp);
            throw new LauncherException("cannot install downloaded binary to " + binary
                + " (" + e + ")");
        }
    }

    private static void makeExecutable(Path binary) {
        try {
            Set<PosixFilePermission> perms = Files.getPosixFilePermissions(binary);
            Set<PosixFilePermission> add = EnumSet.of(
                PosixFilePermission.OWNER_EXECUTE, PosixFilePermission.GROUP_EXECUTE,
                PosixFilePermission.OTHERS_EXECUTE, PosixFilePermission.OWNER_READ,
                PosixFilePermission.GROUP_READ, PosixFilePermission.OTHERS_READ);
            perms.addAll(add);
            Files.setPosixFilePermissions(binary, perms);
        } catch (UnsupportedOperationException ignored) {
            // Windows / non-POSIX filesystem: exec bit does not apply.
        } catch (IOException ignored) {
            // If chmod fails, the exec attempt below reports loud guidance.
        }
    }

    private static void writeBytes(Path p, byte[] data) throws IOException {
        Files.write(p, data);
    }

    private static void deleteQuietly(Path p) {
        try {
            Files.deleteIfExists(p);
        } catch (IOException ignored) {
            // ignore
        }
    }

    // ------------------------------------------------------------------
    // Hash / hex helpers
    // ------------------------------------------------------------------

    private static String sha256Hex(Path file) throws IOException {
        MessageDigest md;
        try {
            md = MessageDigest.getInstance("SHA-256");
        } catch (NoSuchAlgorithmException e) {
            throw new IOException("SHA-256 unavailable", e);
        }
        InputStream in = new FileInputStream(file.toFile());
        try {
            byte[] buf = new byte[64 * 1024];
            int n;
            while ((n = in.read(buf)) != -1) {
                md.update(buf, 0, n);
            }
        } finally {
            in.close();
        }
        return toHex(md.digest());
    }

    private static String toHex(byte[] bytes) {
        StringBuilder sb = new StringBuilder(bytes.length * 2);
        for (byte b : bytes) {
            sb.append(HEX[(b >> 4) & 0xF]);
            sb.append(HEX[b & 0xF]);
        }
        return sb.toString();
    }

    private static byte[] parseHex(String s) throws LauncherException {
        if ((s.length() % 2) != 0) {
            throw new LauncherException("hex string has odd length: " + s.length());
        }
        byte[] out = new byte[s.length() / 2];
        for (int i = 0; i < out.length; i++) {
            int hi = Character.digit(s.charAt(i * 2), 16);
            int lo = Character.digit(s.charAt(i * 2 + 1), 16);
            if (hi < 0 || lo < 0) {
                throw new LauncherException("invalid hex character in: " + s);
            }
            out[i] = (byte) ((hi << 4) | lo);
        }
        return out;
    }

    private static byte[] parseHex32(String s, String what) throws LauncherException {
        if (s.length() != 64) {
            throw new LauncherException(what + " must be exactly 64 hex chars (32-byte "
                + "Ed25519 public key), got " + s.length() + " chars");
        }
        return parseHex(s);
    }

    // ------------------------------------------------------------------
    // Help
    // ------------------------------------------------------------------

    private static void printHelp(String argVersion) {
        String version;
        try {
            version = normalizeTag(resolveVersion(argVersion));
        } catch (Exception e) {
            version = "(unresolved)";
        }
        String asset;
        try {
            asset = candidateAssets().toString();
        } catch (Exception e) {
            asset = "(unsupported platform: " + e.getMessage() + ")";
        }
        System.out.println("RadByte launcher (starter jar, spec R-D4)");
        System.out.println("Pinned RadByte release: " + version);
        System.out.println("Asset candidates for this platform: " + asset);
        System.out.println();
        System.out.println("Usage: java -jar radbyte-launcher.jar [server args...]");
        System.out.println("  Downloads the matching rad-server binary + SHA256S from GitHub");
        System.out.println("  Releases (RadByte0/RadByte) on first run, verifies SHA-256");
        System.out.println("  (plus Ed25519 SHA256S.sig when a pubkey is configured), caches it");
        System.out.println("  under .radbyte/bin/" + version + "/ and execs it in this directory.");
        System.out.println();
        System.out.println("Launcher options (consumed, not forwarded):");
        System.out.println("  --radbyte-version=<tag>   release tag, e.g. v0.17.3 (also env RADBYTE_VERSION)");
        System.out.println("  --radbyte-help            this text, no download");
        System.out.println("  nogui                     stripped (native server is always console-only)");
        System.out.println();
        System.out.println("Every other argument is forwarded verbatim to rad-server.");
        System.out.println("Note: -Xmx only caps this starter JVM, not the native server process.");
        System.out.println("See RadLauncherJar/README.md for security model and requirements.");
    }
}
