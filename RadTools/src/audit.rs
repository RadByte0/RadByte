//! Baseline audits: code-keyword budget and release-artifact size budget.
//!
//! Both commands are std-only for parsing/scanning so they stay usable in
//! CI without extra dependencies. Baselines are simple TOML files mapping
//! a quoted key to an integer (`"path" = 123`); blank lines, `#` comments
//! and `[table]` headers are ignored by the parser.
//!
//! Counting heuristic for the code-keyword audit: a deliberately simple
//! lexical scan counts occurrences of the keyword as a standalone word
//! (not preceded or followed by an ASCII alphanumeric or `_`). It does
//! not parse Rust, so occurrences inside comments and string literals
//! are counted too. That over-count is intentional and stable: the
//! baseline is a budget to explain and re-check, not a proof that any
//! given occurrence is sound. `--update` regenerates the baseline from
//! the current tree; review the resulting diff before committing it.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The keyword counted by the code-keyword audit, as a standalone word.
const KEYWORD: &[u8] = b"unsafe";

// ---------------------------------------------------------------------------
// Baseline TOML (shared, minimal parser)
// ---------------------------------------------------------------------------

fn parse_baseline(text: &str, path: &Path) -> Result<BTreeMap<String, u64>, String> {
    let mut map = BTreeMap::new();
    for (index, raw_line) in text.lines().enumerate() {
        let line = strip_comment(raw_line).trim();
        if line.is_empty() || (line.starts_with('[') && line.ends_with(']')) {
            continue;
        }
        let (key, value) = parse_baseline_line(line).ok_or_else(|| {
            format!(
                "{}:{}: expected `\"key\" = <integer>`, got {line:?}",
                path.display(),
                index + 1
            )
        })?;
        if map.insert(key.clone(), value).is_some() {
            return Err(format!(
                "{}:{}: duplicate baseline key {key:?}",
                path.display(),
                index + 1
            ));
        }
    }
    Ok(map)
}

/// Removes a trailing `#` comment that is not inside a quoted key.
fn strip_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let mut escaped = false;
    for (index, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return &line[..index],
            _ => {}
        }
    }
    line
}

fn parse_baseline_line(line: &str) -> Option<(String, u64)> {
    let (key_part, value_part) = line.split_once('=')?;
    let key_part = key_part.trim();
    let key: String = if let Some(inner) = key_part
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    {
        inner.replace("\\\"", "\"").replace("\\\\", "\\")
    } else if key_part.is_empty() || key_part.starts_with('"') {
        return None;
    } else {
        key_part.to_owned()
    };
    let value: u64 = value_part.trim().replace('_', "").parse().ok()?;
    Some((key, value))
}

fn read_baseline(path: &Path) -> Result<BTreeMap<String, u64>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read baseline {}: {e}", path.display()))?;
    parse_baseline(&text, path)
}

fn escape_key(key: &str) -> String {
    key.replace('\\', "\\\\").replace('"', "\\\"")
}

// ---------------------------------------------------------------------------
// Code-keyword (first audit) scanning
// ---------------------------------------------------------------------------

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Counts standalone-word occurrences of [`KEYWORD`] in `bytes`.
/// See the module docs for the heuristic and its limits.
fn count_keyword(bytes: &[u8]) -> u64 {
    if bytes.len() < KEYWORD.len() {
        return 0;
    }
    let mut count = 0u64;
    for start in 0..=bytes.len() - KEYWORD.len() {
        if &bytes[start..start + KEYWORD.len()] != KEYWORD {
            continue;
        }
        let before_ok = start == 0 || !is_ident_byte(bytes[start - 1]);
        let after_index = start + KEYWORD.len();
        let after_ok = after_index == bytes.len() || !is_ident_byte(bytes[after_index]);
        if before_ok && after_ok {
            count += 1;
        }
    }
    count
}

/// Workspace member paths from the root manifest's `members = [...]`.
/// Falls back to the root itself when it has a `src/` (single-crate
/// trees, e.g. test fixtures) and to an empty list otherwise.
fn workspace_member_dirs(root: &Path) -> Vec<PathBuf> {
    let manifest = root.join("Cargo.toml");
    if let Ok(text) = std::fs::read_to_string(&manifest)
        && let Some(members) = parse_members(&text)
    {
        let mut dirs = Vec::new();
        for member in members {
            if let Some(prefix) = member.strip_suffix("/*") {
                if let Ok(entries) = std::fs::read_dir(root.join(prefix)) {
                    let mut expanded: Vec<PathBuf> = entries
                        .filter_map(Result::ok)
                        .map(|entry| entry.path())
                        .filter(|path| path.join("Cargo.toml").is_file())
                        .collect();
                    expanded.sort();
                    dirs.extend(expanded);
                }
            } else {
                dirs.push(root.join(member));
            }
        }
        if !dirs.is_empty() {
            return dirs;
        }
    }
    if root.join("src").is_dir() {
        vec![root.to_path_buf()]
    } else {
        Vec::new()
    }
}

fn parse_members(manifest: &str) -> Option<Vec<String>> {
    let start = manifest.find("members")?;
    let rest = &manifest[start..];
    let open = rest.find('[')?;
    let close = rest[open..].find(']')? + open;
    let list = &rest[open + 1..close];
    let mut members = Vec::new();
    let mut chars = list.chars();
    while let Some(ch) = chars.next() {
        if ch == '"' {
            let mut member = String::new();
            for inner in chars.by_ref() {
                if inner == '"' {
                    break;
                }
                member.push(inner);
            }
            if !member.is_empty() {
                members.push(member);
            }
        }
    }
    (!members.is_empty()).then_some(members)
}

/// Recursively collects `.rs` files under `dir`.
fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|entry| entry.path());
    for entry in entries {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            if path.file_name().is_some_and(|name| name == "target") {
                continue;
            }
            collect_rs_files(&path, out);
        } else if file_type.is_file() && path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

fn relative_key(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// Scans every workspace crate's `src/**/*.rs` under `root` and returns
/// per-file keyword counts (only files with a non-zero count).
pub fn scan_keyword_counts(root: &Path) -> Result<BTreeMap<String, u64>, String> {
    let root = std::fs::canonicalize(root)
        .map_err(|e| format!("cannot access root {}: {e}", root.display()))?;
    let crate_dirs = workspace_member_dirs(&root);
    if crate_dirs.is_empty() {
        return Err(format!(
            "no workspace crates found under {} (expected a root Cargo.toml with members, or a src/ directory)",
            root.display()
        ));
    }
    let mut files = Vec::new();
    for crate_dir in &crate_dirs {
        collect_rs_files(&crate_dir.join("src"), &mut files);
    }
    files.sort();
    files.dedup();
    let mut counts = BTreeMap::new();
    for file in files {
        let bytes =
            std::fs::read(&file).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
        let count = count_keyword(&bytes);
        if count > 0 {
            counts.insert(relative_key(&root, &file), count);
        }
    }
    Ok(counts)
}

/// Compares current counts against `baseline`. Files missing from the
/// baseline have an allowance of zero, so any counted occurrence in a
/// new/changed file is a violation. Decreases never fail (run with
/// `--update` to tighten the baseline after removing occurrences).
pub fn check_keyword_baseline(
    root: &Path,
    baseline_path: &Path,
) -> Result<BTreeMap<String, u64>, String> {
    let allowed = read_baseline(baseline_path)?;
    let actual = scan_keyword_counts(root)?;
    let mut violations = Vec::new();
    for (file, count) in &actual {
        let allowance = allowed.get(file).copied().unwrap_or(0);
        if *count > allowance {
            violations.push(format!(
                "{file}: {count} > baseline {allowance} (exceeds by {})",
                count - allowance
            ));
        }
    }
    if !violations.is_empty() {
        return Err(format!(
            "{} file(s) exceed {} (run `rad-tools audit unsafe-baseline --update` after reviewing intentional additions):\n{}",
            violations.len(),
            baseline_path.display(),
            violations.join("\n")
        ));
    }
    Ok(actual)
}

/// Regenerates the baseline file from the current tree.
pub fn update_keyword_baseline(root: &Path, baseline_path: &Path) -> Result<(), String> {
    let counts = scan_keyword_counts(root)?;
    let mut text = String::from(
        "# Intentional keyword baseline: per-file allowed counts.\n\
         # Regenerate with: cargo run -p rad-tools -- audit unsafe-baseline --update\n\
         # Heuristic: standalone-word occurrences of the keyword, comments/strings included (see RadTools/src/audit.rs).\n\
         # A new file or an increase over this baseline fails CI until reviewed and regenerated.\n\
         \n[files]\n",
    );
    for (file, count) in &counts {
        text.push_str(&format!("\"{}\" = {count}\n", escape_key(file)));
    }
    if let Some(parent) = baseline_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    std::fs::write(baseline_path, text)
        .map_err(|e| format!("cannot write {}: {e}", baseline_path.display()))?;
    println!(
        "Wrote {} entries to {}",
        counts.len(),
        baseline_path.display()
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Release-artifact size (second audit) scanning
// ---------------------------------------------------------------------------

fn longest_prefix_limit<'a>(
    limits: &'a BTreeMap<String, u64>,
    name: &str,
) -> Option<(&'a str, u64)> {
    limits
        .iter()
        .filter(|(prefix, _)| name.starts_with(prefix.as_str()))
        .max_by_key(|(prefix, _)| prefix.len())
        .map(|(prefix, limit)| (prefix.as_str(), *limit))
}

/// Checks every regular file directly inside `dir` whose basename starts
/// with a baseline key. Files with no matching key (license files, the
/// SHA256S manifest, the RadBridge JAR, ...) are ignored.
pub fn check_size_baseline(dir: &Path, baseline_path: &Path) -> Result<(), String> {
    let limits = read_baseline(baseline_path)?;
    if limits.is_empty() {
        return Err(format!(
            "size baseline {} has no limits",
            baseline_path.display()
        ));
    }
    let entries =
        std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    let mut violations = Vec::new();
    let mut checked = 0usize;
    let mut paths: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some((prefix, limit)) = longest_prefix_limit(&limits, name) else {
            continue;
        };
        checked += 1;
        let size = std::fs::metadata(&path)
            .map_err(|e| format!("cannot stat {}: {e}", path.display()))?
            .len();
        if size > limit {
            violations.push(format!(
                "{name}: {size} bytes > limit {limit} bytes for prefix {prefix:?} (exceeds by {} bytes)",
                size - limit
            ));
        }
    }
    if !violations.is_empty() {
        return Err(format!(
            "{} file(s) in {} exceed {}:\n{}",
            violations.len(),
            dir.display(),
            baseline_path.display(),
            violations.join("\n")
        ));
    }
    println!(
        "Size baseline OK: {checked} matched file(s) in {} within {}",
        dir.display(),
        baseline_path.display()
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

struct AuditArgs {
    positionals: Vec<PathBuf>,
    update: bool,
    baseline: Option<PathBuf>,
    root: Option<PathBuf>,
}

fn parse_audit_args(args: &[OsString], usage: &str) -> Result<AuditArgs, String> {
    let mut parsed = AuditArgs {
        positionals: Vec::new(),
        update: false,
        baseline: None,
        root: None,
    };
    let mut iter = args.iter();
    while let Some(token) = iter.next() {
        let token = token
            .to_str()
            .ok_or_else(|| "arguments must be UTF-8".to_owned())?;
        match token {
            "--update" => parsed.update = true,
            "--baseline" | "--root" => {
                let value = iter
                    .next()
                    .and_then(|v| v.to_str())
                    .ok_or_else(|| format!("missing value for {token}\n{usage}"))?;
                if token == "--baseline" {
                    parsed.baseline = Some(PathBuf::from(value));
                } else {
                    parsed.root = Some(PathBuf::from(value));
                }
            }
            other if other.starts_with("--baseline=") => {
                parsed.baseline = Some(PathBuf::from(&other["--baseline=".len()..]));
            }
            other if other.starts_with("--root=") => {
                parsed.root = Some(PathBuf::from(&other["--root=".len()..]));
            }
            other if other.starts_with("--") => {
                return Err(format!("unknown flag {other:?}\n{usage}"));
            }
            _ => parsed.positionals.push(PathBuf::from(token)),
        }
    }
    Ok(parsed)
}

/// `rad-tools audit unsafe-baseline [--root <dir>] [--baseline <file>] [--update] [root]`
pub fn unsafe_baseline_command(args: &[OsString]) -> Result<(), String> {
    const USAGE: &str = "Usage: rad-tools audit unsafe-baseline [--root <dir>] [--baseline <file>] [--update] [root-directory]";
    let parsed = parse_audit_args(args, USAGE)?;
    if parsed.positionals.len() > 1 {
        return Err(USAGE.to_owned());
    }
    let root = parsed
        .root
        .or_else(|| parsed.positionals.first().cloned())
        .unwrap_or_else(|| PathBuf::from("."));
    let baseline = parsed
        .baseline
        .unwrap_or_else(|| root.join("unsafe-baseline.toml"));
    if parsed.update {
        update_keyword_baseline(&root, &baseline)
    } else {
        let counts = check_keyword_baseline(&root, &baseline)?;
        let total: u64 = counts.values().sum();
        println!(
            "Unsafe baseline OK: {total} counted occurrence(s) in {} file(s) within {}",
            counts.len(),
            baseline.display()
        );
        Ok(())
    }
}

/// `rad-tools audit size-baseline <dir> [--baseline <file>]`
pub fn size_baseline_command(args: &[OsString]) -> Result<(), String> {
    const USAGE: &str = "Usage: rad-tools audit size-baseline <dir> [--baseline <file>]";
    let parsed = parse_audit_args(args, USAGE)?;
    if parsed.update || parsed.root.is_some() || parsed.positionals.len() != 1 {
        return Err(USAGE.to_owned());
    }
    let dir = &parsed.positionals[0];
    let baseline = parsed
        .baseline
        .unwrap_or_else(|| PathBuf::from("size-baseline.toml"));
    check_size_baseline(dir, &baseline)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "radtools_audit_{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, contents).unwrap();
    }

    /// Synthetic two-crate tree: CrateA has counted occurrences in two
    /// files, CrateB has none.
    fn synthetic_tree(root: &Path) {
        write(
            &root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"CrateA\", \"CrateB\"]\n",
        );
        write(
            &root.join("CrateA/src/lib.rs"),
            "pub fn a() { unsafe { let _ = 1; } }\n// unsafe in a comment still counts (documented heuristic)\n",
        );
        write(
            &root.join("CrateA/src/nested/mod.rs"),
            "pub fn b() {}\nfn unsafe_helper() {}\nlet myunsafe = 1;\n",
        );
        write(&root.join("CrateB/src/main.rs"), "fn main() {}\n");
    }

    #[test]
    fn count_keyword_uses_standalone_word_heuristic() {
        assert_eq!(count_keyword(b""), 0);
        assert_eq!(count_keyword(b"unsafe {"), 1);
        assert_eq!(count_keyword(b"unsafe fn f() {}"), 1);
        assert_eq!(count_keyword(b"unsafe impl Send for X {}"), 1);
        assert_eq!(count_keyword(b"unsafe_fn()"), 0);
        assert_eq!(count_keyword(b"myunsafe"), 0);
        assert_eq!(count_keyword(b"unsafe"), 1);
        assert_eq!(count_keyword(b"xunsafe unsafe"), 1);
        assert_eq!(count_keyword(b"unsafe unsafe"), 2);
    }

    #[test]
    fn keyword_scan_counts_per_file_and_ignores_zero_files() {
        let root = test_dir("scan");
        synthetic_tree(&root);

        let counts = scan_keyword_counts(&root).unwrap();
        assert_eq!(counts.get("CrateA/src/lib.rs"), Some(&2));
        assert!(!counts.contains_key("CrateA/src/nested/mod.rs"));
        assert!(!counts.contains_key("CrateB/src/main.rs"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn keyword_baseline_update_then_check_passes_and_tightened_baseline_fails() {
        let root = test_dir("keyword_baseline");
        synthetic_tree(&root);
        let baseline = root.join("unsafe-baseline.toml");

        // Missing baseline is an error, not a silent pass.
        assert!(check_keyword_baseline(&root, &baseline).is_err());

        update_keyword_baseline(&root, &baseline).unwrap();
        let written = std::fs::read_to_string(&baseline).unwrap();
        assert!(written.contains("\"CrateA/src/lib.rs\" = 2"), "{written}");
        check_keyword_baseline(&root, &baseline).unwrap();

        // A tightened baseline (allowance 1 < actual 2) must fail and list the file.
        write(&baseline, "[files]\n\"CrateA/src/lib.rs\" = 1\n");
        let err = check_keyword_baseline(&root, &baseline).unwrap_err();
        assert!(err.contains("CrateA/src/lib.rs"), "{err}");
        assert!(err.contains("2 > baseline 1"), "{err}");

        // A file absent from the baseline has allowance zero.
        write(
            &root.join("CrateB/src/extra.rs"),
            "pub fn c() { unsafe { let _ = 2; } }\n",
        );
        let err = check_keyword_baseline(&root, &baseline).unwrap_err();
        assert!(err.contains("CrateB/src/extra.rs"), "{err}");
        assert!(err.contains("1 > baseline 0"), "{err}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn keyword_command_update_flag_roundtrips() {
        let root = test_dir("keyword_command");
        synthetic_tree(&root);
        let baseline = root.join("unsafe-baseline.toml");
        let root_str = root.to_str().unwrap();
        let baseline_str = baseline.to_str().unwrap();

        let args: Vec<OsString> = ["--root", root_str, "--baseline", baseline_str, "--update"]
            .iter()
            .map(OsString::from)
            .collect();
        unsafe_baseline_command(&args).unwrap();

        let args: Vec<OsString> = ["--root", root_str, "--baseline", baseline_str]
            .iter()
            .map(OsString::from)
            .collect();
        unsafe_baseline_command(&args).unwrap();
        // Unknown flags are rejected.
        assert!(unsafe_baseline_command(&[OsString::from("--nope")]).is_err());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn size_baseline_passes_within_limits_and_ignores_unmatched_files() {
        let dir = test_dir("size_ok");
        let assets = dir.join("assets");
        std::fs::create_dir_all(&assets).unwrap();
        std::fs::write(assets.join("rad-server-x86_64-test"), b"1234").unwrap();
        // Unmatched (huge) files are ignored: licenses, manifest, JAR.
        std::fs::write(assets.join("LICENSE-MIT"), vec![b'x'; 100_000]).unwrap();
        std::fs::write(assets.join("SHA256S"), vec![b'x'; 100_000]).unwrap();
        let baseline = dir.join("size-baseline.toml");
        write(
            &baseline,
            "[limits]\n\"rad-server\" = 1024\n\"rad-proxy\" = 2048\n",
        );

        check_size_baseline(&assets, &baseline).unwrap();

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn size_baseline_fails_listing_files_over_the_longest_prefix_limit() {
        let dir = test_dir("size_over");
        let assets = dir.join("assets");
        std::fs::create_dir_all(&assets).unwrap();
        std::fs::write(assets.join("rad-server-x86_64-test"), vec![b'x'; 5000]).unwrap();
        std::fs::write(
            assets.join("rad-version-26.3-x86_64-test.so"),
            vec![b'x'; 3000],
        )
        .unwrap();
        let baseline = dir.join("size-baseline.toml");
        // Both a short and a long prefix exist; the long one must win for
        // the version library (3000 <= 4096 passes, 5000 > 1024 fails).
        write(
            &baseline,
            "# comment\n\"rad\" = 10\n\"rad-server\" = 1024\n\"rad-version-26.3-\" = 4096\n",
        );

        let err = check_size_baseline(&assets, &baseline).unwrap_err();
        assert!(err.contains("rad-server-x86_64-test"), "{err}");
        assert!(err.contains("5000 bytes > limit 1024"), "{err}");
        assert!(!err.contains("rad-version-26.3"), "{err}");

        // Missing directory and missing baseline are errors.
        assert!(check_size_baseline(&dir.join("nope"), &baseline).is_err());
        assert!(check_size_baseline(&assets, &dir.join("nope.toml")).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn size_command_rejects_missing_dir_argument() {
        assert!(size_baseline_command(&[]).is_err());
        assert!(size_baseline_command(&[OsString::from("--update")]).is_err());
    }

    #[test]
    fn baseline_parser_handles_comments_tables_and_quoted_keys() {
        let parsed = parse_baseline(
            "# heading\n[files]\n\"a/b.rs\" = 3 # trailing\nplain = 42\n\"with\\\"quote\" = 1_000\n",
            Path::new("test.toml"),
        )
        .unwrap();
        assert_eq!(parsed.get("a/b.rs"), Some(&3));
        assert_eq!(parsed.get("plain"), Some(&42));
        assert_eq!(parsed.get("with\"quote"), Some(&1000));
        assert!(parse_baseline("not a baseline line\n", Path::new("test.toml")).is_err());
        assert!(parse_baseline("\"dup\" = 1\n\"dup\" = 2\n", Path::new("test.toml")).is_err());
    }
}
