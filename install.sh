#!/bin/sh
# Garrix installer, for the Pi behind the TV (or any Linux with systemd).
#
#   curl -fsSL https://raw.githubusercontent.com/Quaziimoto/Garrison-Unix/main/install.sh | sudo sh -s -- --kiosk
#
# or from a checkout:  sudo ./install.sh --kiosk
#
# Safe to run again: it upgrades Garrix and keeps your settings, token and history.
#
#   --kiosk               boot the TV straight into the wall (Raspberry Pi OS / Debian: cage + Chromium)
#   --receive-journals    accept errors from your other machines (systemd-journal-remote, port 19532)
#   --local-only          listen on 127.0.0.1 only (a desk machine); default: the whole LAN
#   --from-source         build with cargo instead of downloading a release
#   --version vX.Y.Z      install that release (default: the latest)
#   --uninstall           remove garrix (keeps /etc/garrix and the history; add --purge to remove them)
#   --root DIR            install into DIR instead of / for staging and tests: no users, no services
#   --caretaker           also set up the caretaker's local model: llama.cpp's llama-server (pinned
#                         and checksum-checked) and Qwen3.5-2B, as the garrix-model service
#   --outpost "KEY"       on another machine: let the Pi's caretaker key (ssh-ed25519) run
#                         `garrix outpost` here and nothing else (see "Caretaker outposts" in README.md)
#   --outpost-remove      undo --outpost (keeps /etc/garrix-outpost/outpost.toml unless --purge)
set -eu

REPO="Quaziimoto/Garrison-Unix"
KIOSK=0; JOURNALS=0; LOCAL=0; SOURCE=0; VERSION=latest; UNINSTALL=0; PURGE=0; ROOT=""
OUTPOST_KEY=""; OUTPOST_REMOVE=0; CARETAKER=0

say() { printf '\033[1m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[33mwarning:\033[0m %s\n' "$*" >&2; }
# DIE_HINT: what to do next, added to every error while it's set
DIE_HINT=""
die() { printf '\033[31merror:\033[0m %s%s\n' "$*" "$DIE_HINT" >&2; exit 1; }
# commands that change the running system; staging (--root) only prints them
sys() { if [ -n "$ROOT" ]; then echo "   (staging, skipped) $*"; else "$@"; fi; }
# as the garrix service user: /etc/garrix and /var/lib/garrix are its own, so root must not
# write there (it would follow any symlink planted in them); staging runs it as the caller
# run as the garrix user, from / (the caller's directory may be root's own)
as_garrix() { if [ -n "$ROOT" ]; then "$@"; else (cd / && runuser -u garrix -- "$@"); fi; }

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
      --caretaker) CARETAKER=1 ;;
      -h|--help) sed -n '2,21p' "$0" 2>/dev/null || true; exit 0 ;;
      *) die "unknown option $1 (see --help)" ;;
    esac
    shift
  done
  if [ "$CARETAKER" -eq 1 ] && { [ -n "$OUTPOST_KEY" ] || [ "$OUTPOST_REMOVE$UNINSTALL" != 00 ]; }; then
    die "--caretaker doesn't go with --outpost, --outpost-remove or --uninstall"
  fi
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
  command -v systemctl >/dev/null 2>&1 || [ -n "$ROOT" ] || die "Garrix needs systemd"
}

# Paths (all under $ROOT when staging)
BIN=/usr/local/bin/garrix
ETC=/etc/garrix
SHARE=/usr/local/share/garrix
STATE=/var/lib/garrix
UNIT=/etc/systemd/system/garrix.service

arch() {
  case "${GARRIX_ARCH:-$(uname -m)}" in
    x86_64|amd64) echo x86_64 ;;
    aarch64|arm64) echo aarch64 ;;
    *) echo "" ;;
  esac
}

# Fills $SRC with: garrix (binary), deploy/, garrix.example.toml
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
  [ -f "$d/Cargo.toml" ] && [ -d "$d/crates/garrix" ] && echo "$d"
}

build_from() {
  dir="$1"
  command -v cargo >/dev/null 2>&1 || [ -n "${SUDO_USER:-}" ] || die "building needs Rust: https://rustup.rs (or install a release instead of --from-source)"
  say "Building Garrix from $dir (a few minutes on a Pi)"
  if [ -n "${SUDO_USER:-}" ] && [ "$SUDO_USER" != root ]; then
    # build as the user who ran sudo, with their Rust toolchain; target/ stays theirs
    su - "$SUDO_USER" -c "cd '$dir' && cargo build --release --locked -p garrix" || die "build failed"
  else
    (cd "$dir" && cargo build --release --locked -p garrix) || die "build failed"
  fi
  SRC="$WORK/src"; mkdir -p "$SRC"
  cp "$dir/target/release/garrix" "$SRC/garrix"
  cp -r "$dir/deploy" "$SRC/deploy"
  cp "$dir/garrix.example.toml" "$SRC/"
}

download() {
  a=$(arch)
  [ -n "$a" ] || return 1
  command -v curl >/dev/null 2>&1 || die "curl is needed to download Garrix"
  if [ -n "${GARRIX_RELEASE_URL:-}" ]; then
    base="$GARRIX_RELEASE_URL"   # a mirror, or a local copy for testing
  elif [ "$VERSION" = latest ]; then
    base="https://github.com/$REPO/releases/latest/download"
  else
    base="https://github.com/$REPO/releases/download/$VERSION"
  fi
  name="garrix-$a-linux.tar.gz"
  say "Downloading $name ($VERSION)"
  curl -fsSL -o "$WORK/$name" "$base/$name" || return 1
  curl -fsSL -o "$WORK/SHA256SUMS" "$base/SHA256SUMS" || die "release has no SHA256SUMS; refusing an unchecked download"
  (cd "$WORK" && grep " $name\$" SHA256SUMS | sha256sum -c - >/dev/null) || die "checksum mismatch for $name"
  tar -xzf "$WORK/$name" -C "$WORK"
  SRC="$WORK/garrix"
  [ -x "$SRC/garrix" ] || die "release archive is missing the garrix binary"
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
  install -m 755 "$SRC/garrix" "$ROOT$BIN"
  rm -rf "$ROOT$SHARE/deploy"
  cp -r "$SRC/deploy" "$ROOT$SHARE/deploy"
  install -m 644 "$SRC/garrix.example.toml" "$ROOT$SHARE/garrix.example.toml"
  install -m 644 "$SRC/deploy/garrix.service" "$ROOT$UNIT"
}

setup_user() {
  if ! id garrix >/dev/null 2>&1; then
    say "Creating the garrix system user"
    sys useradd --system --home-dir "$STATE" --shell /usr/sbin/nologin garrix
  fi
  # reading this machine's journal (errors panel)
  if getent group systemd-journal >/dev/null 2>&1; then sys usermod -aG systemd-journal garrix; fi
}

# /etc/garrix and /var/lib/garrix belong to the garrix user, who could plant links there
# for root to follow. So root never writes, chmods or chowns anything inside them: it
# hands over the two directories themselves (chown -h, not recursive: a hard link inside
# would be followed), Garrix's own files are written as garrix, and the secrets live in
# /etc/garrix.env, in root's own /etc.
ENVFILE=/etc/garrix.env
setup_config() {
  sys chown -h garrix:garrix "$ROOT$ETC" "$ROOT$STATE"
  cfg="$ROOT$ETC/garrix.toml"
  if [ -f "$cfg" ]; then
    say "Keeping your settings in $ETC/garrix.toml"
  else
    listen="0.0.0.0:8080"; [ "$LOCAL" -eq 1 ] && listen="127.0.0.1:8080"
    set -- init --starter --listen "$listen" -c "$cfg"
    [ "$JOURNALS" -eq 1 ] && set -- "$@" --receive-journals
    as_garrix "$ROOT$BIN" "$@" >/dev/null
    say "Wrote a starter config: this machine, the example teams and news"
  fi
  setup_env
}

setup_env() {
  env="$ROOT$ENVFILE"
  if [ ! -f "$env" ]; then
    token=$(head -c 24 /dev/urandom | base64 | tr -d '+/=\n')
    umask 077
    cat > "$env" <<EOF
# Secrets for Garrix (read by systemd; keep this file mode 600).
# Needed to save settings, report errors and acknowledge them from other machines:
GARRIX_TOKEN=$token
# Optional: private repos and pull requests (fine-grained, read-only: Actions + Pull requests)
#GITHUB_TOKEN=
# Optional: esports teams (free account at pandascore.co)
#PANDASCORE_TOKEN=
EOF
    umask 022
    NEW_TOKEN="$token"
  fi
  chmod 600 "$env"
  sys chown root:root "$env"
  # where the secrets used to be (never read: the garrix user owns that directory)
  if there "$ROOT$ETC/env"; then
    warn "Garrix's secrets now live in $ENVFILE; copy any tokens you set in $ETC/env into it, then delete $ETC/env"
  fi
}

# a plain file, not a link (a FIFO or a device would hang or worse)
plain_file() { [ -f "$1" ] && [ ! -L "$1" ]; }
there() { [ -e "$1" ] || [ -L "$1" ]; }

# STARTED: this run already started Garrix (staging can't ask systemctl)
STARTED=0
garrix_active() { [ "$STARTED" -eq 1 ] || { [ -z "$ROOT" ] && systemctl is-active --quiet garrix; }; }

start_service() {
  sys systemctl daemon-reload
  if garrix_active; then
    say "Restarting Garrix"
    sys systemctl restart garrix
  else
    say "Starting Garrix"
    sys systemctl enable --now garrix
    STARTED=1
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
  install -m 755 "$SRC/deploy/kiosk.sh" "$ROOT/usr/local/bin/garrix-kiosk"
  install -m 644 "$SRC/deploy/pam-cage" "$ROOT/etc/pam.d/cage"
  install -m 644 "$SRC/deploy/garrix-kiosk.service" "$ROOT/etc/systemd/system/garrix-kiosk.service"
  sys systemctl daemon-reload
  sys systemctl set-default graphical.target
  sys systemctl enable garrix-kiosk
  KIOSK_NOTE="The TV switches to the wall on the next boot (or now: sudo systemctl start garrix-kiosk)."
}

setup_journals() {
  say "Accepting journals from other machines"
  sys sh "$ROOT$SHARE/deploy/pi-journal-remote.sh"
}

uninstall() {
  say "Removing Garrix"
  for u in garrix-kiosk garrix-model garrix; do
    sys systemctl disable --now "$u" 2>/dev/null || true
  done
  rm -f "$ROOT$BIN" "$ROOT$UNIT" "$ROOT/etc/systemd/system/garrix-kiosk.service" \
    "$ROOT/usr/local/bin/garrix-kiosk" "$ROOT/etc/pam.d/cage" "$ROOT$MODEL_UNIT"
  # the caretaker's model and llama.cpp; its key is in $STATE (kept unless --purge)
  rm -rf "$ROOT$SHARE" "$ROOT$LLAMA_DIR" "$ROOT$LLAMA_DIR.new" "$ROOT$MODEL_DIR"
  sys systemctl daemon-reload
  if [ "$PURGE" -eq 1 ]; then
    rm -rf "$ROOT$ETC" "$ROOT$STATE" "$ROOT$ENVFILE"
    sys userdel garrix 2>/dev/null || true
    say "Removed settings and history too"
  else
    say "Kept $ETC, $ENVFILE and $STATE (run again with --uninstall --purge to remove them)"
  fi
}

summary() {
  ip=$(hostname -I 2>/dev/null | awk '{print $1}'); [ -n "$ip" ] || ip=$(hostname)
  [ "$LOCAL" -eq 1 ] && ip=127.0.0.1
  echo
  say "Garrix is running"
  echo "   Wall:      http://$ip:8080/tv/"
  echo "   Settings:  http://$ip:8080/settings     (servers, teams, feeds, look)"
  if [ -n "${NEW_TOKEN:-}" ]; then
    echo "   Token:     $NEW_TOKEN"
    echo "              (the settings page asks for it; it's also in $ENVFILE)"
  fi
  echo "   Logs:      journalctl -u garrix -f"
  [ -n "${KIOSK_NOTE:-}" ] && echo "   $KIOSK_NOTE"
  if [ "$JOURNALS" -eq 1 ]; then
    echo
    echo "   On each machine that should send its errors here:"
    echo "   curl -fsSL https://raw.githubusercontent.com/$REPO/main/deploy/send-errors.sh | sudo sh -s -- $ip"
  fi
  if [ "$CARETAKER" -eq 1 ]; then
    echo
    echo "   Caretaker: on (fixes $CARETAKER_FIXES; see \"Caretaker fixes\" in the README)"
    echo "   Ask it:    garrix ask \"is anything wrong?\""
    pub=""
    # the garrix user owns the file: a FIFO there must not hang the installer
    if plain_file "$ROOT$CARETAKER_KEY.pub"; then
      pub=$(timeout 5 head -c 4096 "$ROOT$CARETAKER_KEY.pub" 2>/dev/null || true)
    fi
    # pasted into a shell inside double quotes: only a plain key and a plain comment
    if [ "$(printf '%s\n' "$pub" | wc -l)" -eq 1 ] \
      && printf '%s\n' "$pub" | LC_ALL=C grep -Eqx 'ssh-ed25519 [A-Za-z0-9+/=]+( [A-Za-z0-9._@-]+)?'; then
      echo "   On each machine it may look after:"
      echo "   curl -fsSL https://raw.githubusercontent.com/$REPO/main/install.sh | sudo sh -s -- --outpost \"$pub\""
      echo "   then set outpost = true on that [[host]] in $ETC/garrix.toml"
    else
      warn "$CARETAKER_KEY.pub isn't one plain ssh-ed25519 public key, so there's no --outpost line to show; the caretaker needs an ed25519 key (delete the .pub and run again to rebuild it from the key)"
    fi
  fi
}

# --- Caretaker: the local model (llama.cpp's llama-server) -------------------------------
# llama.cpp stable v1.1.0. Nothing downloaded is used before its sha256 matches.
LLAMA_TAG=b12774
LLAMA_COMMIT=171527522610996f5f0acf12334e185156ca8f44
LLAMA_SHA256_ARM64=068e15b27cfaf2733855c313baad26fbce84952cbb770500e806073c41aa4214
LLAMA_SHA256_X64=ab5837cca2317cfb7ecb5f85b550934e7355cd9df74cdde6e106581457034dbb
LLAMA_DIR=/usr/local/lib/garrix-llama
MODEL_URL=https://huggingface.co/unsloth/Qwen3.5-2B-GGUF/resolve/f6d5376be1edb4d416d56da11e5397a961aca8ae/Qwen3.5-2B-Q4_K_M.gguf
MODEL_SHA256=aaf42c8b7c3cab2bf3d69c355048d4a0ee9973d48f16c731c0520ee914699223
MODEL_BYTES=1280835840
MODEL_DIR=/usr/local/share/garrix-model
MODEL=$MODEL_DIR/model.gguf
CARETAKER_KEY=$STATE/caretaker_key
MODEL_UNIT=/etc/systemd/system/garrix-model.service
CARETAKER_ARCH_MSG="the caretaker needs a 64-bit OS (aarch64 or x86_64)"

# llama.cpp's name for this machine's architecture in its release assets
llama_arch() {
  case "$(arch)" in
    aarch64) echo arm64 ;;
    x86_64) echo x64 ;;
    *) echo "" ;;
  esac
}

# The checksum to check: an override counts only with its URL override (a mirror or a test).
llama_sha() {
  if [ -n "${GARRIX_LLAMA_URL:-}" ] && [ -n "${GARRIX_LLAMA_SHA256:-}" ]; then
    echo "$GARRIX_LLAMA_SHA256"; return
  fi
  case "$1" in
    arm64) echo "$LLAMA_SHA256_ARM64" ;;
    x64) echo "$LLAMA_SHA256_X64" ;;
    *) die "no llama.cpp release for $1" ;;
  esac
}

model_sha() {
  if [ -n "${GARRIX_MODEL_URL:-}" ] && [ -n "${GARRIX_MODEL_SHA256:-}" ]; then
    echo "$GARRIX_MODEL_SHA256"
  else
    echo "$MODEL_SHA256"
  fi
}

# e.g. 2.41; empty when unknown (not glibc)
glibc_version() {
  if [ -n "${GARRIX_GLIBC_VERSION:-}" ]; then
    echo "$GARRIX_GLIBC_VERSION"
  else
    getconf GNU_LIBC_VERSION 2>/dev/null | awk '{print $2}' || true
  fi
}

# llama.cpp's prebuilt binaries need glibc 2.38 or newer
glibc_ok() {
  gv=$(glibc_version)
  case "$gv" in [0-9]*.[0-9]*) ;; *) return 1 ;; esac
  gmajor=${gv%%.*}; gminor=${gv#*.}; gminor=${gminor%%.*}
  case "$gmajor$gminor" in *[!0-9]*) return 1 ;; esac
  [ "$gmajor" -gt 2 ] || { [ "$gmajor" -eq 2 ] && [ "$gminor" -ge 38 ]; }
}

# Swap a finished $ROOT$LLAMA_DIR.new into place, with its VERSION.
llama_finish() {
  printf '%s\n' "$LLAMA_TAG" > "$ROOT$LLAMA_DIR.new/VERSION"
  chmod -R go-w "$ROOT$LLAMA_DIR.new"
  sys chown -R root:root "$ROOT$LLAMA_DIR.new"
  rm -rf "$ROOT$LLAMA_DIR"
  mv "$ROOT$LLAMA_DIR.new" "$ROOT$LLAMA_DIR"
  say "Installed llama.cpp $LLAMA_TAG in $LLAMA_DIR"
}

llama_prebuilt() {
  la=$(llama_arch)
  lname="llama-$LLAMA_TAG-bin-ubuntu-$la.tar.gz"
  lbase="${GARRIX_LLAMA_URL:-https://github.com/ggml-org/llama.cpp/releases/download/$LLAMA_TAG}"
  lwant=$(llama_sha "$la")
  command -v curl >/dev/null 2>&1 || die "curl is needed to download llama.cpp"
  say "Downloading $lname"
  curl -fsSL -o "$WORK/$lname.part" "$lbase/$lname" || die "can't download $lname; nothing installed"
  lgot=$(sha256sum "$WORK/$lname.part" | cut -d' ' -f1)
  if [ "$lgot" != "$lwant" ]; then
    rm -f "$WORK/$lname.part"
    die "checksum mismatch for $lname; nothing installed"
  fi
  mv "$WORK/$lname.part" "$WORK/$lname"
  rm -rf "$WORK/llama"; mkdir -p "$WORK/llama"
  tar -xzf "$WORK/$lname" -C "$WORK/llama"
  [ -x "$WORK/llama/llama-$LLAMA_TAG/llama-server" ] || die "$lname has no llama-$LLAMA_TAG/llama-server; nothing installed"
  mkdir -p "$ROOT$(dirname $LLAMA_DIR)"
  rm -rf "$ROOT$LLAMA_DIR.new"
  mv "$WORK/llama/llama-$LLAMA_TAG" "$ROOT$LLAMA_DIR.new"
  llama_finish
}

llama_source() {
  lsrc="$WORK/llama.cpp"
  lrepo="https://github.com/ggml-org/llama.cpp.git"
  if command -v apt-get >/dev/null 2>&1; then
    sys apt-get update || warn "apt-get update failed; trying the install anyway"
    sys apt-get install -y build-essential cmake git libssl-dev || die "couldn't install the llama.cpp build tools"
  fi
  # static libraries: a shared build would point its RPATH at $WORK, which is deleted
  set -- -B build -DCMAKE_BUILD_TYPE=Release -DLLAMA_BUILD_TESTS=OFF -DLLAMA_BUILD_EXAMPLES=OFF -DBUILD_SHARED_LIBS=OFF
  if [ -n "$ROOT" ]; then
    sys git clone --depth 1 --branch "$LLAMA_TAG" "$lrepo" "$lsrc"
    sys test "\$(git -C $lsrc rev-parse HEAD)" = "$LLAMA_COMMIT"
    sys cmake -S "$lsrc" "$@"
    sys cmake --build build --target llama-server -j "$(nproc)"
    sys cp "build/bin/*" "$LLAMA_DIR/"
    return
  fi
  for c in git cmake make cc; do
    command -v "$c" >/dev/null 2>&1 || die "building llama.cpp needs $c (git, cmake and a C/C++ compiler)"
  done
  git clone --depth 1 --branch "$LLAMA_TAG" "$lrepo" "$lsrc" || die "can't clone llama.cpp $LLAMA_TAG; nothing installed"
  lhead=$(git -C "$lsrc" rev-parse HEAD)
  [ "$lhead" = "$LLAMA_COMMIT" ] || die "llama.cpp $LLAMA_TAG is commit $lhead, not $LLAMA_COMMIT; nothing installed"
  (cd "$lsrc" && cmake "$@" && cmake --build build --target llama-server -j "$(nproc)") \
    || die "building llama.cpp failed; nothing installed"
  mkdir -p "$ROOT$(dirname $LLAMA_DIR)"
  rm -rf "$ROOT$LLAMA_DIR.new"; mkdir -p "$ROOT$LLAMA_DIR.new"
  cp -a "$lsrc"/build/bin/. "$ROOT$LLAMA_DIR.new/"
  llama_finish
}

# libgomp.so.1, libssl.so.3 and libcrypto.so.3 come from the system
llama_runtime_libs() {
  if command -v apt-get >/dev/null 2>&1; then
    sys apt-get install -y libgomp1 libssl3 || sys apt-get install -y libgomp1 libssl3t64 \
      || warn "couldn't install libgomp1 and libssl3; llama-server needs libgomp.so.1 and libssl.so.3"
  else
    warn "no apt here: make sure libgomp.so.1 and libssl.so.3 (with libcrypto.so.3) are installed for llama-server"
  fi
}

install_llama() {
  if [ "$(cat "$ROOT$LLAMA_DIR/VERSION" 2>/dev/null || true)" = "$LLAMA_TAG" ]; then
    say "llama.cpp $LLAMA_TAG already installed"
    return
  fi
  [ -n "$(arch)" ] || die "$CARETAKER_ARCH_MSG"
  llama_runtime_libs
  gv=$(glibc_version)
  if glibc_ok; then
    llama_prebuilt
  else
    warn "glibc ${gv:-unknown} is older than 2.38: building llama.cpp $LLAMA_TAG from source (about 20-30 minutes on a Pi 5)"
    llama_source
  fi
}

install_model_unit() {
  mkdir -p "$ROOT$(dirname $MODEL_UNIT)"
  install -m 644 "$SRC/deploy/garrix-model.service" "$ROOT$MODEL_UNIT"
}

# free KB on the filesystem that will hold $1 (which may not exist yet)
free_kb() {
  if [ -n "${GARRIX_FREE_KB:-}" ]; then echo "$GARRIX_FREE_KB"; return; fi
  d="$1"
  while [ ! -d "$d" ]; do d=$(dirname "$d"); done
  df -Pk "$d" | awk 'NR == 2 { print $4 }'
}

# MODEL_OK: the model file is already the pinned one (checked once: hashing 1.3 GB takes a while)
MODEL_OK=0
check_model() {
  if [ -f "$ROOT$MODEL" ] && [ "$(sha256sum "$ROOT$MODEL" | cut -d' ' -f1)" = "$(model_sha)" ]; then
    MODEL_OK=1
  fi
}

# Bytes of the model already downloaded by an earlier, cut-off run (0 if none)
model_part_bytes() {
  if plain_file "$ROOT$MODEL.part"; then stat -c %s "$ROOT$MODEL.part"; else echo 0; fi
}

# Before anything else of the caretaker's (llama.cpp may be a half-hour build)
check_model_space() {
  [ "$MODEL_OK" -eq 1 ] && return
  have=$(model_part_bytes)
  # more than the whole model: not a half download of it
  if [ "$have" -gt "$MODEL_BYTES" ]; then rm -f "$ROOT$MODEL.part"; have=0; fi
  mneed=$(((MODEL_BYTES - have) / 1024 + 200 * 1024))
  mfree=$(free_kb "$ROOT$MODEL_DIR")
  case "$mfree" in ''|*[!0-9]*) die "can't tell how much space is free for $MODEL_DIR" ;; esac
  if [ "$mfree" -lt "$mneed" ]; then
    if [ "$have" -eq 0 ]; then
      die "the model needs about 1.5 GB free in $(dirname $MODEL_DIR); only $((mfree / 1024)) MB free"
    fi
    die "the rest of the model download needs about $((mneed / 1024)) MB free in $(dirname $MODEL_DIR); only $((mfree / 1024)) MB free"
  fi
}

# Download into $MODEL.part, going on from whatever is there. A try that got further than
# the last is followed by another (a dropped connection), up to 20 tries; one that got
# nowhere ends it, and the part so far stays for the next run. curl gives up on a
# connection that stalls for a minute, so that it can be resumed too. Sets
# FETCH_RESTARTED=1 if it had to begin again from nothing.
FETCH_RESTARTED=0
fetch_model() {
  murl="$1"
  tries=0
  while [ "$tries" -lt 20 ]; do
    tries=$((tries + 1))
    before=$(model_part_bytes)
    if [ "$before" -ge 1048576 ]; then
      say "Resuming the model download at $((before / 1048576)) MB"
    elif [ "$before" -gt 0 ]; then
      say "Resuming the model download (less than 1 MB so far)"
    fi
    if curl -fL --retry 3 --retry-delay 5 --speed-limit 1024 --speed-time 60 \
      -C - -o "$ROOT$MODEL.part" "$murl"; then return 0; else rc=$?; fi
    # can't go on from this half: the server (or a proxy) ignores ranges (33), or the
    # half is longer than a file:// source (36). Once a run, begin again from nothing.
    # (HTTP 416, a half that is whole or too long, ends in 0: the checksum catches it.)
    if [ "$before" -gt 0 ] && [ "$FETCH_RESTARTED" -eq 0 ]; then
      case "$rc" in 33|36)
        warn "the model download can't go on from the half already here; starting it again"
        rm -f "$ROOT$MODEL.part"
        FETCH_RESTARTED=1
        continue ;;
      esac
    fi
    [ "$(model_part_bytes)" -gt "$before" ] || return 1
    warn "the model download stopped; going on from where it got to"
  done
  return 1
}

model_part_ok() { [ "$(sha256sum "$ROOT$MODEL.part" | cut -d' ' -f1)" = "$(model_sha)" ]; }

fetch_model_or_die() {
  fetch_model "$1" && return
  if [ "$(model_part_bytes)" -gt 0 ]; then
    die "can't download the model; what came is kept in $MODEL.part, and the next run goes on from there"
  fi
  die "can't download the model"
}

install_model() {
  if [ "$MODEL_OK" -eq 1 ]; then
    say "The model is already in place ($MODEL)"
    return
  fi
  command -v curl >/dev/null 2>&1 || die "curl is needed to download the model"
  murl="${GARRIX_MODEL_URL:-$MODEL_URL}"
  mkdir -p "$ROOT$MODEL_DIR"
  chmod 755 "$ROOT$MODEL_DIR"
  # anything that isn't a plain file where the half download goes is no half download
  if [ -e "$ROOT$MODEL.part" ] && ! plain_file "$ROOT$MODEL.part"; then rm -rf "$ROOT$MODEL.part"; fi
  resumed=0
  [ "$(model_part_bytes)" -gt 0 ] && resumed=1
  [ "$resumed" -eq 1 ] || say "Downloading the model (Qwen3.5-2B, about 1.3 GB)"
  part_ok=0
  # a half download that is in fact whole (the run stopped just before the move)
  if [ "$resumed" -eq 1 ] && model_part_ok; then part_ok=1; fi
  if [ "$part_ok" -eq 0 ]; then
    fetch_model_or_die "$murl"
    if model_part_ok; then
      part_ok=1
    elif [ "$resumed" -eq 1 ] && [ "$FETCH_RESTARTED" -eq 0 ]; then
      # the earlier half wasn't a piece of this model: once more, from the start
      rm -f "$ROOT$MODEL.part"
      warn "the resumed model download didn't match its checksum; downloading it again from the start"
      fetch_model_or_die "$murl"
      if model_part_ok; then part_ok=1; fi
    fi
  fi
  if [ "$part_ok" -eq 0 ]; then
    rm -f "$ROOT$MODEL.part"
    die "checksum mismatch for the model download"
  fi
  mv "$ROOT$MODEL.part" "$ROOT$MODEL"
  chmod 644 "$ROOT$MODEL"
  say "Installed the model in $MODEL"
}

# The key the caretaker reaches outposts with. Outposts trust it: never replace it.
setup_caretaker_key() {
  key="$ROOT$CARETAKER_KEY"
  if there "$key" && ! plain_file "$key"; then
    die "$CARETAKER_KEY isn't a plain file; look at it, remove it (outposts then need the new key) and run again"
  fi
  if [ -f "$key" ]; then
    say "Keeping the caretaker key $CARETAKER_KEY"
    if there "$key.pub" && ! plain_file "$key.pub"; then
      warn "$CARETAKER_KEY.pub isn't a plain file; left alone"
    elif [ ! -f "$key.pub" ]; then
      # the redirect too: written by garrix, not by root
      as_garrix sh -c 'umask 022 && ssh-keygen -y -f "$1" > "$1.pub"' sh "$key" \
        || die "can't read the caretaker key $CARETAKER_KEY"
    fi
    return
  fi
  command -v ssh-keygen >/dev/null 2>&1 || die "making the caretaker key needs ssh-keygen (apt-get install openssh-client)"
  mkdir -p "$(dirname "$key")"
  as_garrix ssh-keygen -q -t ed25519 -N '' -C garrix-caretaker -f "$key" >/dev/null </dev/null || die "ssh-keygen failed"
  as_garrix chmod 600 "$key"
  as_garrix chmod 644 "$key.pub"
  say "Made the caretaker key $CARETAKER_KEY"
}

# Garrix's config is the garrix user's: it saves it (and its .bak) itself, as that user
CARETAKER_FIXES=off
caretaker_on() {
  ct_out=$(as_garrix "$ROOT$BIN" caretaker-on -c "$ROOT$ETC/garrix.toml")
  printf '%s\n' "$ct_out"
  case "$ct_out" in *"(fixes are on)"*) CARETAKER_FIXES=on ;; esac
}

start_model() {
  sys systemctl daemon-reload
  mlog="Check: journalctl -u garrix-model -n 50"
  sys systemctl enable garrix-model || warn "couldn't enable garrix-model; it won't start at boot. $mlog"
  if ! sys systemctl restart garrix-model; then
    warn "the model didn't start; Garrix keeps working without it. $mlog"
    return
  fi
  [ -n "$ROOT" ] && return
  say "Waiting for the model to load (up to 3 minutes)"
  waited=0
  while [ "$waited" -lt 180 ]; do
    if curl -fs -m 5 http://127.0.0.1:8081/health >/dev/null 2>&1; then
      say "the model is up"
      return
    fi
    sleep 5
    waited=$((waited + 5))
  done
  warn "the model didn't answer within 3 minutes; Garrix keeps working without it. $mlog"
}

# --- Outposts: let the Pi's caretaker reach this machine -------------------------------
# The caretaker key may run `garrix outpost` as root and nothing else: the forced command
# in authorized_keys picks the program, `restrict` takes away shells, ptys and forwarding,
# and the sudoers line allows exactly that one command line (sudo's env_reset stays on).
OUTPOST_USER=garrix-outpost
OUTPOST_HOME=/var/lib/garrix-outpost
OUTPOST_SUDOERS=/etc/sudoers.d/garrix-outpost
# its own root-only directory: /etc/garrix is writable by the garrix service user,
# and the outpost (as root) refuses a policy anyone but root could have written
OUTPOST_ETC=/etc/garrix-outpost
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
    || die "--outpost needs one ssh-ed25519 public key, like \"ssh-ed25519 AAAA... garrix-caretaker\" (no quotes inside)"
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
  install -m 755 -o root -g root "$SRC/garrix" "$BIN"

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

  say "Letting the caretaker key run garrix outpost (and nothing else)"
  keys=$(mktemp "$OUTPOST_HOME/.ssh/.authorized_keys.XXXXXX") || die "can't write in $OUTPOST_HOME/.ssh"
  TMP_FILES="$TMP_FILES $keys"
  printf '%s\n' "restrict,command=\"sudo -n /usr/local/bin/garrix outpost\" $OUTPOST_KEY" > "$keys"
  chown root:root "$keys"
  chmod 644 "$keys"
  mv -f "$keys" "$OUTPOST_HOME/.ssh/authorized_keys"

  # sudo reads every file in /etc/sudoers.d without a dot in its name: write a dotted
  # temp file, check it, and only then move it into place
  rules=$(mktemp /etc/sudoers.d/.garrix-outpost.XXXXXX) || die "can't write in /etc/sudoers.d"
  TMP_FILES="$TMP_FILES $rules"
  printf '%s\n' 'garrix-outpost ALL=(root) NOPASSWD: /usr/local/bin/garrix outpost' > "$rules"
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
# What the garrix caretaker may fix on this machine (`garrix outpost`).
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
#   wpa_supplicant*, iwd.service, connman*, systemd-*, dbus*, garrix*, getty@*,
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
  say "Outpost ready. From the Pi: garrix outpost-call <this host's name in garrix.toml> overview"
  echo "   First set outpost = true on this machine's [[host]] in the Pi's /etc/garrix/garrix.toml."
  echo "   Undo: sudo sh install.sh --outpost-remove"
}

remove_outpost() {
  say "Removing the garrix outpost"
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
  echo "   $BIN stays (remove it with --uninstall if Garrix itself isn't used here)."
  echo "   On the Pi: set outpost = false (or remove it) on this machine's [[host]]."
}

main() {
  parse_args "$@"
  if [ -n "$OUTPOST_KEY" ]; then setup_outpost; return; fi
  if [ "$OUTPOST_REMOVE" -eq 1 ]; then remove_outpost; return; fi
  if [ "$UNINSTALL" -eq 1 ]; then uninstall; return; fi
  # before get_files, which would otherwise fall back to building from a checkout
  if [ "$CARETAKER" -eq 1 ] && [ -z "$(arch)" ]; then die "$CARETAKER_ARCH_MSG"; fi
  get_files
  install_files
  setup_user
  if [ -z "$ROOT" ]; then
    command -v runuser >/dev/null 2>&1 || die "installing needs runuser (util-linux)"
  fi
  setup_config
  [ "$JOURNALS" -eq 1 ] && setup_journals
  if [ "$CARETAKER" -eq 1 ]; then
    # a first install: bring the wall up now, so it runs even if a caretaker step fails
    garrix_active || start_service
    # after any error here, a re-run is the fix
    DIE_HINT=" (Garrix itself is installed; once that's sorted, run the same command again)"
    check_model
    check_model_space
    install_llama
    install_model_unit
    install_model
    setup_caretaker_key
    DIE_HINT=""
    caretaker_on
  fi
  start_service
  [ "$CARETAKER" -eq 1 ] && start_model
  [ "$KIOSK" -eq 1 ] && setup_kiosk
  summary
}

[ "${GARRIX_INSTALL_NO_MAIN:-}" = 1 ] || main "$@"
