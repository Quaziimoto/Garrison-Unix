#!/bin/sh
# walldeck installer, for the Pi behind the TV (or any Linux with systemd).
#
#   curl -fsSL https://raw.githubusercontent.com/Quaziimoto/walldeck/main/install.sh | sudo sh -s -- --kiosk
#
# or from a checkout:  sudo ./install.sh --kiosk
#
# Safe to run again: it upgrades walldeck and keeps your settings, token and history.
#
#   --kiosk               boot the TV straight into the wall (Raspberry Pi OS / Debian: cage + Chromium)
#   --receive-journals    accept errors from your other machines (systemd-journal-remote, port 19532)
#   --local-only          listen on 127.0.0.1 only (a desk machine); default: the whole LAN
#   --from-source         build with cargo instead of downloading a release
#   --version vX.Y.Z      install that release (default: the latest)
#   --uninstall           remove walldeck (keeps /etc/walldeck and the history; add --purge to remove them)
#   --root DIR            install into DIR instead of / for staging and tests: no users, no services
set -eu

REPO="Quaziimoto/walldeck"
KIOSK=0; JOURNALS=0; LOCAL=0; SOURCE=0; VERSION=latest; UNINSTALL=0; PURGE=0; ROOT=""

say() { printf '\033[1m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[33mwarning:\033[0m %s\n' "$*" >&2; }
die() { printf '\033[31merror:\033[0m %s\n' "$*" >&2; exit 1; }
# commands that change the running system; staging (--root) only prints them
sys() { if [ -n "$ROOT" ]; then echo "   (staging, skipped) $*"; else "$@"; fi; }

parse_args() {
  while [ $# -gt 0 ]; do
    case "$1" in
      --kiosk) KIOSK=1 ;;
      --receive-journals) JOURNALS=1 ;;
      --local-only) LOCAL=1 ;;
      --from-source) SOURCE=1 ;;
      --version) shift; VERSION="${1:?--version needs a value like v0.1.0}" ;;
      --uninstall) UNINSTALL=1 ;;
      --purge) PURGE=1 ;;
      --root) shift; ROOT="${1:?--root needs a directory}"; ROOT="${ROOT%/}" ;;
      -h|--help) sed -n '2,20p' "$0" 2>/dev/null || true; exit 0 ;;
      *) die "unknown option $1 (see --help)" ;;
    esac
    shift
  done
  if [ -z "$ROOT" ] && [ "$(id -u)" -ne 0 ]; then
    die "run as root: sudo sh install.sh (or --root DIR to stage without root)"
  fi
  command -v systemctl >/dev/null 2>&1 || [ -n "$ROOT" ] || die "walldeck needs systemd"
}

# Paths (all under $ROOT when staging)
BIN=/usr/local/bin/walldeck
ETC=/etc/walldeck
SHARE=/usr/local/share/walldeck
STATE=/var/lib/walldeck
UNIT=/etc/systemd/system/walldeck.service

arch() {
  case "$(uname -m)" in
    x86_64|amd64) echo x86_64 ;;
    aarch64|arm64) echo aarch64 ;;
    *) echo "" ;;
  esac
}

# Fills $SRC with: walldeck (binary), deploy/, walldeck.example.toml
WORK=""
cleanup() { [ -n "$WORK" ] && rm -rf "$WORK"; }
trap cleanup EXIT

checkout_dir() {
  d=$(cd "$(dirname "$0")" 2>/dev/null && pwd) || return 1
  [ -f "$d/Cargo.toml" ] && [ -d "$d/crates/walldeck" ] && echo "$d"
}

build_from() {
  dir="$1"
  command -v cargo >/dev/null 2>&1 || [ -n "${SUDO_USER:-}" ] || die "building needs Rust: https://rustup.rs (or install a release instead of --from-source)"
  say "Building walldeck from $dir (a few minutes on a Pi)"
  if [ -n "${SUDO_USER:-}" ] && [ "$SUDO_USER" != root ]; then
    # build as the user who ran sudo, with their Rust toolchain; target/ stays theirs
    su - "$SUDO_USER" -c "cd '$dir' && cargo build --release --locked -p walldeck" || die "build failed"
  else
    (cd "$dir" && cargo build --release --locked -p walldeck) || die "build failed"
  fi
  SRC="$WORK/src"; mkdir -p "$SRC"
  cp "$dir/target/release/walldeck" "$SRC/walldeck"
  cp -r "$dir/deploy" "$SRC/deploy"
  cp "$dir/walldeck.example.toml" "$SRC/"
}

download() {
  a=$(arch)
  [ -n "$a" ] || return 1
  command -v curl >/dev/null 2>&1 || die "curl is needed to download walldeck"
  if [ -n "${WALLDECK_RELEASE_URL:-}" ]; then
    base="$WALLDECK_RELEASE_URL"   # a mirror, or a local copy for testing
  elif [ "$VERSION" = latest ]; then
    base="https://github.com/$REPO/releases/latest/download"
  else
    base="https://github.com/$REPO/releases/download/$VERSION"
  fi
  name="walldeck-$a-linux.tar.gz"
  say "Downloading $name ($VERSION)"
  curl -fsSL -o "$WORK/$name" "$base/$name" || return 1
  curl -fsSL -o "$WORK/SHA256SUMS" "$base/SHA256SUMS" || die "release has no SHA256SUMS; refusing an unchecked download"
  (cd "$WORK" && grep " $name\$" SHA256SUMS | sha256sum -c - >/dev/null) || die "checksum mismatch for $name"
  tar -xzf "$WORK/$name" -C "$WORK"
  SRC="$WORK/walldeck"
  [ -x "$SRC/walldeck" ] || die "release archive is missing the walldeck binary"
}

get_files() {
  WORK=$(mktemp -d)
  here=$(checkout_dir || true)
  if [ "$SOURCE" -eq 1 ]; then
    if [ -n "$here" ]; then build_from "$here"; return; fi
    command -v git >/dev/null 2>&1 || die "--from-source outside a checkout needs git"
    git clone --depth 1 "https://github.com/$REPO.git" "$WORK/repo" >/dev/null 2>&1 || die "can't clone $REPO"
    build_from "$WORK/repo"
    return
  fi
  if download; then return; fi
  if [ -n "$here" ]; then
    warn "no release download for $(uname -m); building from this checkout instead"
    build_from "$here"
    return
  fi
  die "no release for $(uname -m) yet; run with --from-source (needs Rust: https://rustup.rs)"
}

install_files() {
  say "Installing to ${ROOT:-/}"
  mkdir -p "$ROOT$(dirname $BIN)" "$ROOT$SHARE" "$ROOT$ETC" "$ROOT$STATE" "$ROOT$(dirname $UNIT)"
  install -m 755 "$SRC/walldeck" "$ROOT$BIN"
  rm -rf "$ROOT$SHARE/deploy"
  cp -r "$SRC/deploy" "$ROOT$SHARE/deploy"
  install -m 644 "$SRC/walldeck.example.toml" "$ROOT$SHARE/walldeck.example.toml"
  install -m 644 "$SRC/deploy/walldeck.service" "$ROOT$UNIT"
}

setup_user() {
  if ! id walldeck >/dev/null 2>&1; then
    say "Creating the walldeck system user"
    sys useradd --system --home-dir "$STATE" --shell /usr/sbin/nologin walldeck
  fi
  # reading this machine's journal (errors panel)
  if getent group systemd-journal >/dev/null 2>&1; then sys usermod -aG systemd-journal walldeck; fi
}

setup_config() {
  cfg="$ROOT$ETC/walldeck.toml"
  if [ -f "$cfg" ]; then
    say "Keeping your settings in $ETC/walldeck.toml"
  else
    listen="0.0.0.0:8080"; [ "$LOCAL" -eq 1 ] && listen="127.0.0.1:8080"
    set -- init --starter --listen "$listen" -c "$cfg"
    [ "$JOURNALS" -eq 1 ] && set -- "$@" --receive-journals
    "$ROOT$BIN" "$@" >/dev/null
    say "Wrote a starter config: this machine, the example teams and news"
  fi
  env="$ROOT$ETC/env"
  if [ ! -f "$env" ]; then
    token=$(head -c 24 /dev/urandom | base64 | tr -d '+/=\n')
    umask 077
    cat > "$env" <<EOF
# Secrets for walldeck (read by systemd; keep this file mode 600).
# Needed to save settings, report errors and acknowledge them from other machines:
WALLDECK_TOKEN=$token
# Optional: private repos and pull requests (fine-grained, read-only: Actions + Pull requests)
#GITHUB_TOKEN=
# Optional: esports teams (free account at pandascore.co)
#PANDASCORE_TOKEN=
EOF
    umask 022
    NEW_TOKEN="$token"
  fi
  chmod 600 "$env"
  sys chown -R walldeck:walldeck "$ROOT$ETC" "$ROOT$STATE"
  sys chown root:root "$env"
}

start_service() {
  sys systemctl daemon-reload
  if [ -z "$ROOT" ] && systemctl is-active --quiet walldeck; then
    say "Restarting walldeck"
    systemctl restart walldeck
  else
    say "Starting walldeck"
    sys systemctl enable --now walldeck
  fi
}

setup_kiosk() {
  say "Setting up the kiosk: the TV boots into the wall"
  if [ -z "$ROOT" ]; then
    command -v apt-get >/dev/null 2>&1 || { warn "--kiosk needs Raspberry Pi OS or Debian (apt); skipped"; return; }
    apt-get install -y cage chromium fonts-noto-core curl || apt-get install -y cage chromium-browser fonts-noto-core curl
    if ! command -v chromium >/dev/null 2>&1 && command -v chromium-browser >/dev/null 2>&1; then
      ln -sf "$(command -v chromium-browser)" /usr/local/bin/chromium
    fi
    id kiosk >/dev/null 2>&1 || useradd --create-home --groups video,render,input kiosk
  fi
  mkdir -p "$ROOT/etc/pam.d" "$ROOT/usr/local/bin"
  install -m 755 "$SRC/deploy/kiosk.sh" "$ROOT/usr/local/bin/walldeck-kiosk"
  install -m 644 "$SRC/deploy/pam-cage" "$ROOT/etc/pam.d/cage"
  install -m 644 "$SRC/deploy/walldeck-kiosk.service" "$ROOT/etc/systemd/system/walldeck-kiosk.service"
  sys systemctl daemon-reload
  sys systemctl set-default graphical.target
  sys systemctl enable walldeck-kiosk
  KIOSK_NOTE="The TV switches to the wall on the next boot (or now: sudo systemctl start walldeck-kiosk)."
}

setup_journals() {
  say "Accepting journals from other machines"
  sys sh "$ROOT$SHARE/deploy/pi-journal-remote.sh"
}

uninstall() {
  say "Removing walldeck"
  for u in walldeck-kiosk walldeck; do
    sys systemctl disable --now "$u" 2>/dev/null || true
  done
  rm -f "$ROOT$BIN" "$ROOT$UNIT" "$ROOT/etc/systemd/system/walldeck-kiosk.service" \
    "$ROOT/usr/local/bin/walldeck-kiosk" "$ROOT/etc/pam.d/cage"
  rm -rf "$ROOT$SHARE"
  sys systemctl daemon-reload
  if [ "$PURGE" -eq 1 ]; then
    rm -rf "$ROOT$ETC" "$ROOT$STATE"
    sys userdel walldeck 2>/dev/null || true
    say "Removed settings and history too"
  else
    say "Kept $ETC and $STATE (run again with --uninstall --purge to remove them)"
  fi
}

summary() {
  ip=$(hostname -I 2>/dev/null | awk '{print $1}'); [ -n "$ip" ] || ip=$(hostname)
  [ "$LOCAL" -eq 1 ] && ip=127.0.0.1
  echo
  say "walldeck is running"
  echo "   Wall:      http://$ip:8080/tv/"
  echo "   Settings:  http://$ip:8080/settings     (servers, teams, feeds, look)"
  if [ -n "${NEW_TOKEN:-}" ]; then
    echo "   Token:     $NEW_TOKEN"
    echo "              (the settings page asks for it; it's also in $ETC/env)"
  fi
  echo "   Logs:      journalctl -u walldeck -f"
  [ -n "${KIOSK_NOTE:-}" ] && echo "   $KIOSK_NOTE"
  if [ "$JOURNALS" -eq 1 ]; then
    echo
    echo "   On each machine that should send its errors here:"
    echo "   curl -fsSL https://raw.githubusercontent.com/$REPO/main/deploy/send-errors.sh | sudo sh -s -- $ip"
  fi
}

main() {
  parse_args "$@"
  if [ "$UNINSTALL" -eq 1 ]; then uninstall; return; fi
  get_files
  install_files
  setup_user
  setup_config
  [ "$JOURNALS" -eq 1 ] && setup_journals
  start_service
  [ "$KIOSK" -eq 1 ] && setup_kiosk
  summary
}

main "$@"
