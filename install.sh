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
#   --outpost "KEY"       on another machine: let the Pi's caretaker key (ssh-ed25519) run
#                         `walldeck outpost` here and nothing else (see "Caretaker outposts" in README.md)
#   --outpost-remove      undo --outpost (keeps /etc/walldeck-outpost/outpost.toml unless --purge)
set -eu

REPO="Quaziimoto/walldeck"
KIOSK=0; JOURNALS=0; LOCAL=0; SOURCE=0; VERSION=latest; UNINSTALL=0; PURGE=0; ROOT=""
OUTPOST_KEY=""; OUTPOST_REMOVE=0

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
      --outpost) shift; OUTPOST_KEY="${1:?--outpost needs the caretaker public key from the Pi}" ;;
      --outpost-remove) OUTPOST_REMOVE=1 ;;
      -h|--help) sed -n '2,19p' "$0" 2>/dev/null || true; exit 0 ;;
      *) die "unknown option $1 (see --help)" ;;
    esac
    shift
  done
  if [ -n "$OUTPOST_KEY" ] || [ "$OUTPOST_REMOVE" -eq 1 ]; then
    # before the root check, so a bad key is refused before anything else happens
    [ -n "$OUTPOST_KEY" ] && check_outpost_key "$OUTPOST_KEY"
    if [ -n "$OUTPOST_KEY" ] && [ "$OUTPOST_REMOVE" -eq 1 ]; then die "use either --outpost or --outpost-remove"; fi
    if [ "$KIOSK$JOURNALS$LOCAL$UNINSTALL" != 0000 ] || [ -n "$ROOT" ]; then
      die "--outpost and --outpost-remove run on their own (only --from-source, --version or --purge go with them)"
    fi
  fi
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
WORK=""; TMP_FILES=""
cleanup() {
  [ -n "$WORK" ] && rm -rf "$WORK"
  # half-written outpost files (a dot in the name: sudo never reads them, but don't leave them)
  for f in $TMP_FILES; do rm -f "$f"; done
  return 0
}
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

# --- Outposts: let the Pi's caretaker reach this machine -------------------------------
# The caretaker key may run `walldeck outpost` as root and nothing else: the forced command
# in authorized_keys picks the program, `restrict` takes away shells, ptys and forwarding,
# and the sudoers line allows exactly that one command line (sudo's env_reset stays on).
OUTPOST_USER=walldeck-outpost
OUTPOST_HOME=/var/lib/walldeck-outpost
OUTPOST_SUDOERS=/etc/sudoers.d/walldeck-outpost
# its own root-only directory: /etc/walldeck is writable by the walldeck service user,
# and the outpost (as root) refuses a policy anyone but root could have written
OUTPOST_ETC=/etc/walldeck-outpost
OUTPOST_POLICY=$OUTPOST_ETC/outpost.toml

# One ssh-ed25519 public key on one line, no quotes (it must not break out of the options).
check_outpost_key() {
  nl='
'
  case "$1" in *"$nl"*) die "--outpost: the key must be on one line" ;; esac
  if printf '%s' "$1" | LC_ALL=C grep -q '[[:cntrl:]]'; then
    die "--outpost: the key has control characters in it"
  fi
  printf '%s\n' "$1" | LC_ALL=C grep -Eqx 'ssh-ed25519 [A-Za-z0-9+/=]+( [^"]*)?' \
    || die "--outpost needs one ssh-ed25519 public key, like \"ssh-ed25519 AAAA... walldeck-caretaker\" (no quotes inside)"
}

# The outpost user, as passwd has it: home and shell must be ours, or we leave it alone.
check_outpost_user() {
  entry=$(getent passwd "$OUTPOST_USER" 2>/dev/null) || return 0
  home_shell=$(printf '%s\n' "$entry" | cut -d: -f6,7)
  [ "$home_shell" = "$OUTPOST_HOME:/bin/sh" ] \
    || die "user $OUTPOST_USER already exists with home:shell $home_shell, not $OUTPOST_HOME:/bin/sh; not changing it (remove it or fix it by hand, then run again)"
}

setup_outpost() {
  for c in sudo visudo useradd usermod getent; do
    command -v "$c" >/dev/null 2>&1 || die "--outpost needs $c"
  done
  check_outpost_user
  if [ -f /etc/sudoers ] && ! grep -Eq '^[#@]includedir[[:space:]]+/etc/sudoers\.d' /etc/sudoers; then
    warn "/etc/sudoers doesn't include /etc/sudoers.d; add '@includedir /etc/sudoers.d' (visudo) or the outpost can't run"
  fi

  get_files
  say "Installing $BIN"
  mkdir -p "$(dirname $BIN)"
  install -m 755 -o root -g root "$SRC/walldeck" "$BIN"

  if ! id "$OUTPOST_USER" >/dev/null 2>&1; then
    say "Creating the $OUTPOST_USER system user"
    useradd --system --create-home --home-dir "$OUTPOST_HOME" --shell /bin/sh "$OUTPOST_USER"
  fi
  # '*': no valid password, but not "locked" ('!'), which sshd without PAM refuses even for keys
  usermod -p '*' "$OUTPOST_USER"
  if [ -L "$OUTPOST_HOME" ] || [ -L "$OUTPOST_HOME/.ssh" ]; then
    die "$OUTPOST_HOME or its .ssh is a symlink; not writing through it"
  fi
  if [ -d "$OUTPOST_HOME/.ssh/authorized_keys" ]; then
    die "$OUTPOST_HOME/.ssh/authorized_keys is a directory; remove it, then run again"
  fi
  # all root's: the outpost user (logged in as the caretaker key) can't change its own
  # key or the ledger; sshd's StrictModes accepts root-owned files
  mkdir -p "$OUTPOST_HOME/.ssh"
  chown root:root "$OUTPOST_HOME" "$OUTPOST_HOME/.ssh"
  chmod 755 "$OUTPOST_HOME" "$OUTPOST_HOME/.ssh"

  say "Letting the caretaker key run walldeck outpost (and nothing else)"
  keys=$(mktemp "$OUTPOST_HOME/.ssh/.authorized_keys.XXXXXX") || die "can't write in $OUTPOST_HOME/.ssh"
  TMP_FILES="$TMP_FILES $keys"
  printf '%s\n' "restrict,command=\"sudo -n /usr/local/bin/walldeck outpost\" $OUTPOST_KEY" > "$keys"
  chown root:root "$keys"
  chmod 644 "$keys"
  mv -f "$keys" "$OUTPOST_HOME/.ssh/authorized_keys"

  # sudo reads every file in /etc/sudoers.d without a dot in its name: write a dotted
  # temp file, check it, and only then move it into place
  rules=$(mktemp /etc/sudoers.d/.walldeck-outpost.XXXXXX) || die "can't write in /etc/sudoers.d"
  TMP_FILES="$TMP_FILES $rules"
  printf '%s\n' 'walldeck-outpost ALL=(root) NOPASSWD: /usr/local/bin/walldeck outpost' > "$rules"
  chown root:root "$rules"
  chmod 440 "$rules"
  if ! visudo -cf "$rules" >/dev/null; then
    rm -f "$rules"
    die "visudo rejected the sudoers line; nothing was added to /etc/sudoers.d"
  fi
  mv -f "$rules" "$OUTPOST_SUDOERS"

  if [ -L "$OUTPOST_ETC" ] || [ -L "$OUTPOST_POLICY" ]; then
    die "$OUTPOST_ETC or its outpost.toml is a symlink; the outpost would refuse it"
  fi
  mkdir -p "$OUTPOST_ETC"
  chown root:root "$OUTPOST_ETC"
  chmod 755 "$OUTPOST_ETC"
  if [ -f "$OUTPOST_POLICY" ]; then
    chown root:root "$OUTPOST_POLICY"
    chmod go-w "$OUTPOST_POLICY"
    say "Keeping this machine's outpost policy in $OUTPOST_POLICY"
  else
    umask 022
    cat > "$OUTPOST_POLICY" <<'EOF'
# What the walldeck caretaker may fix on this machine (`walldeck outpost`).
#
# FIXES ARE ON BY DEFAULT. With nothing set here, the caretaker may (as root, rate-limited)
# restart a failed unit, vacuum the journal down to 500M and clean the package cache.
# It starts a job only if the unit is in start_allow. To only let it look, change the
# fixes line below to: fixes = false
#
# Every field is optional; the value shown is the default. Lists hold unit names
# ("nginx" means nginx.service); a trailing * matches by prefix.
#
# The built-in deny list always applies and nothing here can lift it. Never restarted
# or started (a trailing * matches by prefix; aliases are resolved and checked too):
#   sshd.service, ssh.service, networking.service, NetworkManager*, dhcpcd*,
#   wpa_supplicant*, iwd.service, connman*, systemd-*, dbus*, walldeck*, getty@*,
#   serial-getty@*, autovt@*, user@*, display-manager.service, gdm.service,
#   gdm3.service, sddm.service, lightdm.service

# Allow fixes at all (restart_unit, vacuum_journal, clean_package_cache, start_job).
# false: the caretaker can only look.
#fixes = true

# Units never to restart or start, on top of the built-in list.
#deny = []

# Units that may be restarted while still running (a failed unit may always be restarted).
#restart_allow = []

# Units start_job may start (e.g. a backup job that missed its check-in).
#start_allow = []

# vacuum_journal never shrinks the journal below this.
#journal_floor = "500M"
EOF
    chown root:root "$OUTPOST_POLICY"
    chmod 644 "$OUTPOST_POLICY"
    say "Wrote $OUTPOST_POLICY (every setting commented out, defaults shown)"
  fi

  echo
  say "Outpost ready. From the Pi: walldeck outpost-call <this host's name in walldeck.toml> overview"
  echo "   First set outpost = true on this machine's [[host]] in the Pi's /etc/walldeck/walldeck.toml."
  echo "   Undo: sudo sh install.sh --outpost-remove"
}

remove_outpost() {
  say "Removing the walldeck outpost"
  rm -f "$OUTPOST_SUDOERS"
  if id "$OUTPOST_USER" >/dev/null 2>&1; then
    check_outpost_user
    userdel -r "$OUTPOST_USER" || true   # non-zero also when only the mail spool was missing
    if id "$OUTPOST_USER" >/dev/null 2>&1; then
      die "couldn't remove user $OUTPOST_USER (still logged in?); the sudoers file is already gone"
    fi
  fi
  rm -rf "$OUTPOST_HOME"
  if [ "$PURGE" -eq 1 ]; then
    gone=""
    if [ -e "$OUTPOST_POLICY" ] || [ -L "$OUTPOST_POLICY" ]; then
      rm -f "$OUTPOST_POLICY"
      gone="$OUTPOST_POLICY"
    fi
    if [ -d "$OUTPOST_ETC" ] && [ ! -L "$OUTPOST_ETC" ]; then
      if rmdir "$OUTPOST_ETC" 2>/dev/null; then
        gone="${gone:+$gone and }$OUTPOST_ETC"
      else
        warn "kept $OUTPOST_ETC: there are other files in it"
      fi
    fi
    if [ -n "$gone" ]; then say "Removed $gone too"; fi
  elif [ -f "$OUTPOST_POLICY" ]; then
    say "Kept $OUTPOST_POLICY (run again with --outpost-remove --purge to remove it)"
  fi
  echo "   $BIN stays (remove it with --uninstall if walldeck itself isn't used here)."
  echo "   On the Pi: set outpost = false (or remove it) on this machine's [[host]]."
}

main() {
  parse_args "$@"
  if [ -n "$OUTPOST_KEY" ]; then setup_outpost; return; fi
  if [ "$OUTPOST_REMOVE" -eq 1 ]; then remove_outpost; return; fi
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
