#!/bin/sh
# RadByte Linux installer (spec CLEAN_ROOM_26_3_SPEC.md §7.3 R-D3).
# Root-only, POSIX sh, systemd hosts (x86_64/aarch64). Downloads a
# SHA-256-verified release binary, smoke-tests it, swaps it into place,
# and installs a hardened unit running as nologin user "radbyte".
# Re-runs are updates: <dir>/server is preserved; choices are recorded
# in <dir>/server/installer.conf.
#
# Asset naming (verified against v0.17.3 release assets):
#   uname -m x86_64|amd64 -> *-x86_64-unknown-linux-{gnu,musl}
#   uname -m aarch64|arm64 -> *-aarch64-unknown-linux-{gnu,musl}
#   component server|proxy|limbo -> rad-server|rad-proxy|rad-limbo
# Libc: prefer -gnu when listed in SHA256S, else -musl; force with
# RADBYTE_INSTALL_LIBC=gnu|musl. Asset names carry no version part.
#
# SHA256S (SHA256SUMS pre-0.17.2) is always downloaded and verified,
# failing closed. If SHA256S.sig exists AND rad-tools is on PATH AND a
# release public key is configured, the signature is verified too
# (fail-closed); empty key = warn-and-skip. v0.17.3 has no .sig asset.
# RELEASE_PUBKEY: hex Ed25519 key from `rad-tools release keygen`
# (generate offline, keep the private key only in the release CI
# secret, publish only this hex; see release.yml signing step).
RELEASE_PUBKEY="${RADBYTE_RELEASE_PUBKEY:-}"
# Console: stdout/stderr go to the journal (journalctl -u <svc> -f);
# no interactive stdin console under systemd.
set -eu
die()  { printf 'install.sh: error: %s\n' "$*" >&2; exit 1; }
warn() { printf 'install.sh: warning: %s\n' "$*" >&2; }
info() { printf 'install.sh: %s\n' "$*"; }

usage() {
    cat <<'EOF'
Usage: install.sh [options]
Root-only Linux (x86_64/aarch64) + systemd RadByte installer. Verifies
SHA-256 (and SHA256S.sig via rad-tools when configured), smoke-tests
the binary, swaps it in, creates nologin user radbyte, installs a
hardened unit. Re-runs update in place, preserving <dir>/server.
Options (RADBYTE_INSTALL_* env equivalents in brackets):
  --component server|proxy|limbo  default server [.._COMPONENT]
  --dir DIR                       default /opt/radbyte [.._DIR]
  --version V                     e.g. v0.17.3/0.17.3; default latest via
                                  GitHub API [.._VERSION]
  --port N                        patch port key in existing config if
                                  present, else guidance [.._PORT]
  --service NAME                  unit base, default radbyte-<component> [.._SERVICE]
  --repo OWNER/REPO               default RadByte0/RadByte [.._REPO]
  --accept-eula                   accept Minecraft EULA (server) [.._ACCEPT_EULA=1]
  --no-start                      install files+unit, do not enable/start [.._NO_START=1]
  --force                         overwrite despite recorded component [.._FORCE=1]
  -y, --yes                       non-interactive purge confirm [.._YES=1]
  --uninstall                     remove unit/user/binary, keep server dir
  --purge                         uninstall + remove dir (typed confirm unless -y)
  -h, --help                      this help
Env: RADBYTE_INSTALL_LIBC=gnu|musl, RADBYTE_RELEASE_PUBKEY=<hex32>.
EOF
}

# --- defaults (env) + argument parsing ------------------------------------
COMPONENT="${RADBYTE_INSTALL_COMPONENT:-server}"
INSTALL_DIR="${RADBYTE_INSTALL_DIR:-/opt/radbyte}"
VERSION="${RADBYTE_INSTALL_VERSION:-}"
PORT_IN="${RADBYTE_INSTALL_PORT:-}"
SERVICE_IN="${RADBYTE_INSTALL_SERVICE:-}"
REPO="${RADBYTE_INSTALL_REPO:-RadByte0/RadByte}"
LIBC_IN="${RADBYTE_INSTALL_LIBC:-}"
flag_value() { case "$1" in 1|true|TRUE|yes|YES) printf '1' ;; *) printf '0' ;; esac; }
ACCEPT_EULA="$(flag_value "${RADBYTE_INSTALL_ACCEPT_EULA:-}")"
NO_START="$(flag_value "${RADBYTE_INSTALL_NO_START:-}")"
FORCE="$(flag_value "${RADBYTE_INSTALL_FORCE:-}")"
YES="$(flag_value "${RADBYTE_INSTALL_YES:-}")"
UNINSTALL="$(flag_value "${RADBYTE_INSTALL_UNINSTALL:-}")"
PURGE="$(flag_value "${RADBYTE_INSTALL_PURGE:-}")"
if [ -n "$SERVICE_IN" ]; then SERVICE_GIVEN=1; else SERVICE_GIVEN=0; fi

while [ "$#" -gt 0 ]; do
    case "$1" in
        --component) [ "$#" -ge 2 ] || die "--component requires a value"; COMPONENT="$2"; shift 2 ;;
        --component=*) COMPONENT="${1#--component=}"; shift ;;
        --dir) [ "$#" -ge 2 ] || die "--dir requires a value"; INSTALL_DIR="$2"; shift 2 ;;
        --dir=*) INSTALL_DIR="${1#--dir=}"; shift ;;
        --version) [ "$#" -ge 2 ] || die "--version requires a value"; VERSION="$2"; shift 2 ;;
        --version=*) VERSION="${1#--version=}"; shift ;;
        --port) [ "$#" -ge 2 ] || die "--port requires a value"; PORT_IN="$2"; shift 2 ;;
        --port=*) PORT_IN="${1#--port=}"; shift ;;
        --service) [ "$#" -ge 2 ] || die "--service requires a value"; SERVICE_IN="$2"; SERVICE_GIVEN=1; shift 2 ;;
        --service=*) SERVICE_IN="${1#--service=}"; SERVICE_GIVEN=1; shift ;;
        --repo) [ "$#" -ge 2 ] || die "--repo requires a value"; REPO="$2"; shift 2 ;;
        --repo=*) REPO="${1#--repo=}"; shift ;;
        --accept-eula) ACCEPT_EULA=1; shift ;;
        --no-start) NO_START=1; shift ;;
        --force) FORCE=1; shift ;;
        -y|--yes) YES=1; shift ;;
        --uninstall) UNINSTALL=1; shift ;;
        --purge) PURGE=1; UNINSTALL=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) usage >&2; die "unknown option: $1" ;;
    esac
done

case "$COMPONENT" in
    server) BINARY="rad-server"; CONFIG_NAME="server.toml"; DEFAULT_PORT="25567" ;;
    proxy)  BINARY="rad-proxy";  CONFIG_NAME="proxy.toml";  DEFAULT_PORT="25565" ;;
    limbo)  BINARY="rad-limbo";  CONFIG_NAME="limbo.toml";  DEFAULT_PORT="25566" ;;
    *) die "invalid --component '$COMPONENT' (want server|proxy|limbo)" ;;
esac
case "$INSTALL_DIR" in /*) ;; *) die "--dir must be an absolute path (got '$INSTALL_DIR')" ;; esac
case "$INSTALL_DIR" in ""|"/"|"."|"..") die "refusing unsafe --dir '$INSTALL_DIR'" ;; esac
case "$REPO" in */*) ;; *) die "invalid --repo '$REPO' (want OWNER/REPO)" ;; esac
if [ "$SERVICE_GIVEN" -eq 1 ]; then SERVICE="$SERVICE_IN"; else SERVICE="radbyte-$COMPONENT"; fi
case "$SERVICE" in *.service) SERVICE="${SERVICE%.service}" ;; esac
case "$SERVICE" in ""|*[!A-Za-z0-9_.@-]*) die "invalid --service name '$SERVICE'" ;; esac
if [ -n "$PORT_IN" ]; then
    case "$PORT_IN" in *[!0-9]*) die "invalid --port '$PORT_IN' (want 1-65535)" ;; esac
    if [ "$PORT_IN" -lt 1 ] || [ "$PORT_IN" -gt 65535 ]; then die "invalid --port '$PORT_IN' (want 1-65535)"; fi
fi

# --- helpers ---------------------------------------------------------------
download_file() { # $1=url $2=dest; nonzero on failure (safe under `if`)
    if command -v curl >/dev/null 2>&1; then curl -fsSL --retry 3 -o "$2" "$1"
    elif command -v wget >/dev/null 2>&1; then wget -q -O "$2" "$1"
    else warn "neither curl nor wget found; cannot download"; return 1; fi
}
fetch_stdout() { # $1=url
    if command -v curl >/dev/null 2>&1; then curl -fsSL --retry 3 "$1"
    elif command -v wget >/dev/null 2>&1; then wget -q -O - "$1"
    else warn "neither curl nor wget found; cannot download"; return 1; fi
}
sha256_of() { # $1=file
    if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | awk '{print $1}'
    elif command -v shasum >/dev/null 2>&1; then shasum -a 256 "$1" | awk '{print $1}'
    else warn "neither sha256sum nor shasum found"; return 1; fi
}
manifest_has_asset() { # $1=asset $2=manifest
    awk -v n="$1" '{name=$2; sub(/^\*/, "", name); if (name == n) found=1} END {exit(found ? 0 : 1)}' "$2"
}
manifest_expected_sha() { # $1=asset $2=manifest
    awk -v n="$1" '{name=$2; sub(/^\*/, "", name); if (name == n) {print $1; exit}}' "$2"
}
conf_get() { # $1=key $2=file
    if [ -f "$2" ]; then awk -v k="$1" -F '=' '$1 == k {sub(/^[^=]*=/, ""); print; exit}' "$2"; fi
}
patch_port_key() { # $1=file $2=key $3=port (temp+rewrite keeps inode/perms)
    _ppk_tmp="$1.radbyte-tmp"
    if sed -e "s/^[[:space:]]*$2[[:space:]]*=.*/$2 = $3/" "$1" > "$_ppk_tmp"; then
        cat "$_ppk_tmp" > "$1"; rm -f "$_ppk_tmp"; return 0
    fi
    rm -f "$_ppk_tmp"; return 1
}
eula_file_accepted() { # $1=eula.txt
    [ -f "$1" ] || return 1
    awk -F '=' '{k=$1; v=$2; sub(/^[[:space:]]+|[[:space:]]+$/, "", k); sub(/^[[:space:]]+|[[:space:]]+$/, "", v);
        if (tolower(k) == "eula" && tolower(v) == "true") ok=1} END {exit(ok ? 0 : 1)}' "$1"
}
require_root() {
    [ "$(id -u)" = "0" ] || die "must run as root. Re-run with sudo."
}
require_linux_systemd() {
    [ "$(uname -s)" = "Linux" ] || die "Linux only (detected uname -s: $(uname -s))"
    command -v systemctl >/dev/null 2>&1 || die "systemd not found (no systemctl)"
    [ -d /run/systemd/system ] || warn "systemctl present but /run/systemd/system missing; is systemd PID 1?"
}
arch_prefix() {
    case "$(uname -m)" in
        x86_64|amd64) printf 'x86_64' ;;
        aarch64|arm64) printf 'aarch64' ;;
        *) die "unsupported architecture '$(uname -m)' (want x86_64 or aarch64)" ;;
    esac
}
TMP_WORK=""
trap 'if [ -n "$TMP_WORK" ] && [ -d "$TMP_WORK" ]; then rm -rf "$TMP_WORK"; fi' 0
trap 'exit 129' 1; trap 'exit 130' 2; trap 'exit 143' 15

# --- uninstall -------------------------------------------------------------
do_uninstall() {
    require_root; require_linux_systemd
    SERVER_DIR="$INSTALL_DIR/server"; CONF_FILE="$SERVER_DIR/installer.conf"
    if [ -f "$CONF_FILE" ]; then
        if [ "$SERVICE_GIVEN" -eq 0 ]; then
            _ui_svc="$(conf_get service_name "$CONF_FILE")"
            [ -n "$_ui_svc" ] && SERVICE="$_ui_svc"
        fi
        _ui_bin="$(conf_get binary "$CONF_FILE")"
        [ -n "$_ui_bin" ] && BINARY="$_ui_bin"
    fi
    UNIT_FILE="/etc/systemd/system/$SERVICE.service"
    if [ "$PURGE" -eq 1 ] && [ "$YES" -ne 1 ]; then
        printf 'install.sh: about to PURGE %s (unit, user, binary, config, worlds, logs).\n' "$INSTALL_DIR" >&2
        printf 'install.sh: type PURGE to confirm: ' >&2
        if [ -r /dev/tty ]; then IFS= read -r _ui_reply < /dev/tty || _ui_reply=""
        else IFS= read -r _ui_reply || _ui_reply=""; fi
        [ "$_ui_reply" = "PURGE" ] || die "purge not confirmed; nothing removed"
    fi
    if [ -f "$UNIT_FILE" ]; then
        info "stopping/disabling $SERVICE and removing $UNIT_FILE"
        systemctl stop "$SERVICE" 2>/dev/null || true
        systemctl disable "$SERVICE" 2>/dev/null || true
        rm -f "$UNIT_FILE"; systemctl daemon-reload || true
    else info "no unit file at $UNIT_FILE (already removed?)"; fi
    if [ -d "$INSTALL_DIR/bin" ] || [ -d "$INSTALL_DIR/bin.old" ]; then
        info "removing $INSTALL_DIR/bin (+bin.old)"
        rm -rf "${INSTALL_DIR:?}/bin" "${INSTALL_DIR:?}/bin.old" "${INSTALL_DIR:?}/.bin.new"
    fi
    LINK_PATH="/usr/local/bin/$BINARY"
    if [ -L "$LINK_PATH" ]; then
        case "$(readlink "$LINK_PATH" 2>/dev/null || true)" in
            "$INSTALL_DIR"/*) rm -f "$LINK_PATH"; info "removed link $LINK_PATH" ;;
            *) info "leaving $LINK_PATH (not a link into $INSTALL_DIR)" ;;
        esac
    fi
    if id radbyte >/dev/null 2>&1; then
        info "removing system user radbyte"
        userdel radbyte 2>/dev/null || warn "userdel radbyte failed; remove manually"
    fi
    if [ "$PURGE" -eq 1 ]; then
        info "purging $INSTALL_DIR"; rm -rf "$INSTALL_DIR"; info "purge complete"
    else
        if [ -d "$SERVER_DIR" ]; then
            info "kept $SERVER_DIR (config/worlds/player data) and $INSTALL_DIR/logs"
        else info "no $SERVER_DIR present; nothing kept"; fi
        info "uninstall complete (add --purge to remove $INSTALL_DIR entirely)"
    fi
}
if [ "$UNINSTALL" -eq 1 ]; then do_uninstall; exit 0; fi

# --- install: preflight, version, download, verify -------------------------
require_root; require_linux_systemd
ARCH_PREFIX="$(arch_prefix)"
SERVER_DIR="$INSTALL_DIR/server"; LOGS_DIR="$INSTALL_DIR/logs"; BIN_DIR="$INSTALL_DIR/bin"
CONF_FILE="$SERVER_DIR/installer.conf"
if [ -f "$CONF_FILE" ] && [ "$FORCE" -ne 1 ]; then
    _pf_prev="$(conf_get component "$CONF_FILE")"
    if [ -n "$_pf_prev" ] && [ "$_pf_prev" != "$COMPONENT" ]; then
        die "existing install in $INSTALL_DIR is component '$_pf_prev'; pass --force to overwrite"
    fi
fi
if [ -z "$VERSION" ]; then
    info "resolving latest release of $REPO via the GitHub API"
    _pf_json="$(fetch_stdout "https://api.github.com/repos/$REPO/releases/latest")" ||
        die "failed to query latest release from the GitHub API"
    VERSION="$(printf '%s\n' "$_pf_json" | grep -o '"tag_name"[[:space:]]*:[[:space:]]*"[^"]*"' |
        head -n 1 | sed -e 's/.*"tag_name"[[:space:]]*:[[:space:]]*"//' -e 's/"$//')"
    [ -n "$VERSION" ] || die "could not parse tag_name from the GitHub API response"
fi
case "$VERSION" in v*) ;; *) VERSION="v$VERSION" ;; esac
RELEASE_BASE="https://github.com/$REPO/releases/download/$VERSION"
info "installing $BINARY $VERSION for $ARCH_PREFIX"
TMP_WORK="$(mktemp -d)" || die "mktemp -d failed"

MANIFEST_NAME="SHA256S"; MANIFEST="$TMP_WORK/$MANIFEST_NAME"
if ! download_file "$RELEASE_BASE/$MANIFEST_NAME" "$MANIFEST"; then
    MANIFEST_NAME="SHA256SUMS"; MANIFEST="$TMP_WORK/$MANIFEST_NAME"
    download_file "$RELEASE_BASE/$MANIFEST_NAME" "$MANIFEST" ||
        die "could not download a checksum manifest ($VERSION); refusing unverified install"
fi
[ -s "$MANIFEST" ] || die "downloaded manifest $MANIFEST_NAME is empty; refusing"

SIG_NAME="$MANIFEST_NAME.sig"; SIG_FILE="$TMP_WORK/$SIG_NAME"
if download_file "$RELEASE_BASE/$SIG_NAME" "$SIG_FILE" && [ -s "$SIG_FILE" ]; then
    if command -v rad-tools >/dev/null 2>&1; then
        if [ -z "$RELEASE_PUBKEY" ]; then
            warn "$SIG_NAME present but no release pubkey configured; skipping signature check (checksum still verified)"
        else
            info "verifying $SIG_NAME with rad-tools"
            rad-tools release verify --public-key "$RELEASE_PUBKEY" "$MANIFEST" "$SIG_FILE" ||
                die "signature verification of $MANIFEST_NAME failed; refusing to install"
        fi
    else warn "$SIG_NAME present but rad-tools not on PATH; skipping signature check (checksum still verified)"; fi
else
    rm -f "$SIG_FILE"; info "no $SIG_NAME asset for $VERSION; checksum-only verification"
fi

ASSET_BASE="$BINARY-$ARCH_PREFIX-unknown-linux"
if [ -n "$LIBC_IN" ]; then
    case "$LIBC_IN" in gnu|musl) ;; *) die "invalid RADBYTE_INSTALL_LIBC '$LIBC_IN' (want gnu|musl)" ;; esac
    LIBC="$LIBC_IN"; ASSET="$ASSET_BASE-$LIBC"
    manifest_has_asset "$ASSET" "$MANIFEST" || die "asset $ASSET not listed in $MANIFEST_NAME for $VERSION"
elif manifest_has_asset "$ASSET_BASE-gnu" "$MANIFEST"; then
    LIBC="gnu"; ASSET="$ASSET_BASE-gnu"
elif manifest_has_asset "$ASSET_BASE-musl" "$MANIFEST"; then
    LIBC="musl"; ASSET="$ASSET_BASE-musl"
else die "no $ASSET_BASE-gnu/-musl asset listed in $MANIFEST_NAME for $VERSION"; fi
info "asset: $ASSET"
download_file "$RELEASE_BASE/$ASSET" "$TMP_WORK/$ASSET" || die "download failed: $RELEASE_BASE/$ASSET"
EXPECTED_SHA="$(manifest_expected_sha "$ASSET" "$MANIFEST")"
[ -n "$EXPECTED_SHA" ] || die "no SHA-256 entry for $ASSET in $MANIFEST_NAME; refusing"
ACTUAL_SHA="$(sha256_of "$TMP_WORK/$ASSET")" || die "could not hash $ASSET"
[ "$EXPECTED_SHA" = "$ACTUAL_SHA" ] ||
    die "SHA-256 mismatch for $ASSET (expected $EXPECTED_SHA, got $ACTUAL_SHA); refusing"
info "SHA-256 verified: $ACTUAL_SHA"

chmod 0755 "$TMP_WORK/$ASSET"; SMOKE_OUT="$TMP_WORK/smoke.out"
if ! (cd "$TMP_WORK" && "./$ASSET" --version >"$SMOKE_OUT" 2>&1 </dev/null); then
    die "smoke test failed ('$ASSET --version' nonzero); output: $(cat "$SMOKE_OUT")"
fi
info "smoke test ok: $(head -n 1 "$SMOKE_OUT")"

# --- dirs, system user, atomic-ish swap ------------------------------------
mkdir -p "$SERVER_DIR" "$LOGS_DIR" "$INSTALL_DIR"
if [ -x /usr/sbin/nologin ]; then NOLOGIN_SHELL="/usr/sbin/nologin"; else NOLOGIN_SHELL="/bin/false"; fi
if ! id radbyte >/dev/null 2>&1; then
    command -v useradd >/dev/null 2>&1 || die "user radbyte absent and no useradd available"
    info "creating system user radbyte (shell $NOLOGIN_SHELL, home $SERVER_DIR)"
    useradd --system --no-create-home --home-dir "$SERVER_DIR" --shell "$NOLOGIN_SHELL" radbyte ||
        die "useradd for radbyte failed"
fi
# Stage in .bin.new, move old bin to bin.old, move new tree into place.
# bin.old survives until a successful restart (or manual verification).
STAGE_DIR="$INSTALL_DIR/.bin.new"
rm -rf "$STAGE_DIR"; mkdir -p "$STAGE_DIR"
cp "$TMP_WORK/$ASSET" "$STAGE_DIR/$BINARY"; chmod 0755 "$STAGE_DIR/$BINARY"
rm -rf "$INSTALL_DIR/bin.old"
if [ -e "$BIN_DIR" ]; then mv "$BIN_DIR" "$INSTALL_DIR/bin.old" || die "could not move existing $BIN_DIR aside"; fi
if ! mv "$STAGE_DIR" "$BIN_DIR"; then
    if [ -e "$INSTALL_DIR/bin.old" ] && [ ! -e "$BIN_DIR" ]; then mv "$INSTALL_DIR/bin.old" "$BIN_DIR" || true; fi
    die "could not move staged binary into place at $BIN_DIR"
fi
info "binary installed: $BIN_DIR/$BINARY"
LINK_PATH="/usr/local/bin/$BINARY"
if [ ! -e "$LINK_PATH" ] && [ ! -L "$LINK_PATH" ]; then
    ln -s "$BIN_DIR/$BINARY" "$LINK_PATH" 2>/dev/null && info "linked $LINK_PATH" || true
else
    case "$(readlink "$LINK_PATH" 2>/dev/null || true)" in
        "$INSTALL_DIR"/*) ln -sf "$BIN_DIR/$BINARY" "$LINK_PATH" || true ;;
        *) warn "$LINK_PATH exists and is not ours; leaving it alone" ;;
    esac
fi
chown radbyte:radbyte "$SERVER_DIR" "$LOGS_DIR" "$BIN_DIR" "$BIN_DIR/$BINARY" 2>/dev/null || true
chown -R radbyte:radbyte "$SERVER_DIR" "$LOGS_DIR" 2>/dev/null || true

# --- port (patch key if present, else guidance) ----------------------------
CONFIG_FILE="$SERVER_DIR/$CONFIG_NAME"
if [ -n "$PORT_IN" ]; then
    EFFECTIVE_PORT="$PORT_IN"
    if [ -f "$CONFIG_FILE" ]; then
        _port_patched=""
        for _key in port server_port; do
            if grep -q "^[[:space:]]*${_key}[[:space:]]*=" "$CONFIG_FILE" && patch_port_key "$CONFIG_FILE" "$_key" "$PORT_IN"; then
                _port_patched="$_key"; break
            fi
        done
        if [ -n "$_port_patched" ]; then
            info "set $_port_patched = $PORT_IN in $CONFIG_FILE"
            chown radbyte:radbyte "$CONFIG_FILE" 2>/dev/null || true
        else warn "no port/server_port key in $CONFIG_FILE; edit bind_addr manually for port $PORT_IN"; fi
    else warn "no $CONFIG_FILE yet for port $PORT_IN; edit listen settings after first start"; fi
else
    EFFECTIVE_PORT="$DEFAULT_PORT"
    info "no --port given; $COMPONENT default port hint is $EFFECTIVE_PORT (see $CONFIG_FILE)"
fi

# --- EULA gate (server only): files+unit install, but no enable/start -----
EULA_ACCEPTED=0
if [ "$COMPONENT" = "server" ]; then
    if [ "$ACCEPT_EULA" -eq 1 ] || eula_file_accepted "$SERVER_DIR/eula.txt"; then
        EULA_ACCEPTED=1
    elif [ -r /dev/tty ]; then
        printf 'install.sh: RadServer needs the Minecraft EULA (https://aka.ms/MinecraftEULA). Accept? [y/N] ' > /dev/tty
        IFS= read -r _eula_reply < /dev/tty || _eula_reply=""
        case "$_eula_reply" in y|Y|yes|YES) EULA_ACCEPTED=1 ;; esac
    fi
    if [ "$EULA_ACCEPTED" -eq 1 ]; then
        printf '# By changing the setting below to TRUE you are indicating your agreement to Mojang'\''s EULA (https://aka.ms/MinecraftEULA).\neula=true\n' > "$SERVER_DIR/eula.txt"
        chown radbyte:radbyte "$SERVER_DIR/eula.txt" 2>/dev/null || true
        info "Minecraft EULA accepted (eula.txt written)"
    else warn "Minecraft EULA not accepted; service will NOT be enabled or started"; fi
fi

# --- systemd unit (hardened) ------------------------------------------------
UNIT_FILE="/etc/systemd/system/$SERVICE.service"
info "writing unit $UNIT_FILE"
{
    printf '%s\n' \
        "# RadByte $COMPONENT ($BINARY $VERSION) via scripts/install.sh." \
        "# Console: stdout/stderr go to the journal; no interactive stdin console." \
        "#   journalctl -u $SERVICE -f" \
        '[Unit]' "Description=RadByte $COMPONENT" 'After=network.target' '' \
        '[Service]' 'Type=simple' 'User=radbyte' \
        "WorkingDirectory=$SERVER_DIR" \
        "ExecStart=$BIN_DIR/$BINARY --config $CONFIG_FILE" \
        'Restart=on-failure' 'TimeoutStopSec=180' 'LimitNOFILE=65536' \
        'NoNewPrivileges=true' 'PrivateTmp=true' 'ProtectSystem=full'
    if [ "$COMPONENT" = "server" ] && [ "$EULA_ACCEPTED" -eq 1 ]; then
        printf '%s\n' 'Environment=EULA=true' 'Environment=RADBYTE_EULA=true'
    fi
    printf '%s\n' '' '[Install]' 'WantedBy=multi-user.target'
} > "$UNIT_FILE"
chmod 0644 "$UNIT_FILE"
systemctl daemon-reload || die "systemctl daemon-reload failed"

{ # record choices for idempotent re-runs / uninstall
    printf 'component=%s\nbinary=%s\ninstall_dir=%s\nservice_name=%s\n' "$COMPONENT" "$BINARY" "$INSTALL_DIR" "$SERVICE"
    printf 'version=%s\nasset=%s\narch=%s\nlibc=%s\nport=%s\nconfig=%s\n' "$VERSION" "$ASSET" "$ARCH_PREFIX" "$LIBC" "$EFFECTIVE_PORT" "$CONFIG_FILE"
    printf 'eula_accepted=%s\nno_start=%s\nforce=%s\ninstalled_at=%s\n' "$EULA_ACCEPTED" "$NO_START" "$FORCE" "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
} > "$CONF_FILE"
chown radbyte:radbyte "$CONF_FILE" 2>/dev/null || true
info "recorded choices in $CONF_FILE"

# --- start (rollback to bin.old if the new binary will not start) ----------
WANT_START=0
if [ "$NO_START" -ne 1 ]; then
    if [ "$COMPONENT" != "server" ] || [ "$EULA_ACCEPTED" -eq 1 ]; then WANT_START=1; fi
fi
if [ "$WANT_START" -eq 1 ]; then
    info "enabling and (re)starting $SERVICE"
    systemctl enable "$SERVICE" >/dev/null 2>&1 || warn "systemctl enable $SERVICE failed (continuing)"
    _start_ok=0
    if systemctl restart "$SERVICE" 2>/dev/null; then
        _i=0
        while [ "$_i" -lt 5 ]; do
            if systemctl is-active --quiet "$SERVICE"; then _start_ok=1; break; fi
            _i=$((_i + 1)); sleep 1
        done
    fi
    if [ "$_start_ok" -eq 1 ]; then
        if [ -d "$INSTALL_DIR/bin.old" ]; then rm -rf "$INSTALL_DIR/bin.old"; info "service active; previous binary removed"; fi
    elif [ -d "$INSTALL_DIR/bin.old" ]; then
        warn "new binary failed to start; rolling back to bin.old"
        rm -rf "$INSTALL_DIR/bin.failed" || true
        mv "$BIN_DIR" "$INSTALL_DIR/bin.failed" || true
        mv "$INSTALL_DIR/bin.old" "$BIN_DIR" || true
        ln -sf "$BIN_DIR/$BINARY" "$LINK_PATH" 2>/dev/null || true
        systemctl restart "$SERVICE" 2>/dev/null || true
        die "failed to start with $VERSION; previous binary restored (broken new binary: $INSTALL_DIR/bin.failed; journalctl -u $SERVICE -f)"
    else die "service failed to start; see: journalctl -u $SERVICE -f"; fi
else
    if [ "$COMPONENT" = "server" ] && [ "$EULA_ACCEPTED" -ne 1 ]; then
        info "not enabling/starting: accept the EULA first, e.g. re-run with --accept-eula, or:"
        info "  $BIN_DIR/$BINARY --accept-eula   # writes $SERVER_DIR/eula.txt"
        info "then: systemctl enable --now $SERVICE"
    else info "not starting (--no-start); start with: systemctl enable --now $SERVICE"; fi
    if [ -d "$INSTALL_DIR/bin.old" ]; then info "previous binary kept at $INSTALL_DIR/bin.old until new one is verified"; fi
fi

# --- summary + join hint -----------------------------------------------------
printf '\ninstall.sh: done (%s %s, asset %s)\n' "$BINARY" "$VERSION" "$ASSET"
printf 'install.sh: binary=%s config=%s service=%s logs=%s\n' "$BIN_DIR/$BINARY" "$CONFIG_FILE" "$SERVICE" "$LOGS_DIR"
if [ "$COMPONENT" = "server" ]; then
    printf 'install.sh: join hint: players use proxy port %s; this server listens on %s (bind_addr in %s).\n' "$DEFAULT_PORT" "$EFFECTIVE_PORT" "$CONFIG_FILE"
else
    printf 'install.sh: join hint: connect to port %s on this host (see %s).\n' "$EFFECTIVE_PORT" "$CONFIG_FILE"
fi
