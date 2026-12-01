#!/bin/sh
# Run once on each machine that should send its errors to walldeck (as root):
#   sudo sh send-errors.sh pi-manager        (the Pi's hostname or IP)
# Works on CachyOS/Arch and RHEL 9 (and Fedora/Debian). Untested on RHEL so far.
set -eu
[ "$(id -u)" -eq 0 ] || { echo "run as root (sudo)"; exit 1; }
PI="${1:?usage: send-errors.sh <pi hostname or IP> [port]}"
PORT="${2:-19532}"

. /etc/os-release
like="${ID:-} ${ID_LIKE:-}"
case "$like" in
  *arch*)            # CachyOS, Arch: systemd-journal-upload ships with systemd
    : ;;
  *rhel*|*fedora*|*centos*)
    dnf install -y systemd-journal-remote ;;
  *debian*|*ubuntu*)
    apt-get install -y systemd-journal-remote ;;
  *) echo "unknown distribution '$ID'; install systemd-journal-upload yourself"; exit 1 ;;
esac

bin=""
for d in /usr/lib/systemd /lib/systemd; do
  [ -x "$d/systemd-journal-upload" ] && bin="$d/systemd-journal-upload" && break
done
[ -n "$bin" ] || { echo "systemd-journal-upload not found after install"; exit 1; }

mkdir -p /etc/systemd/journal-upload.conf.d
cat > /etc/systemd/journal-upload.conf.d/walldeck.conf <<CONF
[Upload]
URL=http://$PI:$PORT
CONF

# Start uploading from now, not the whole history. journal-upload keeps its position in
# this state file; seeding it with the newest cursor skips the backlog.
state_dir=/var/lib/systemd/journal-upload
mkdir -p "$state_dir"
cursor="$(journalctl -n 1 -o export --no-pager | sed -n 's/^__CURSOR=//p')"
if [ -n "$cursor" ] && [ ! -s "$state_dir/state" ]; then
  printf 'LAST_CURSOR=%s\n' "$cursor" > "$state_dir/state"
fi
chown -R systemd-journal-upload:systemd-journal-upload "$state_dir" 2>/dev/null || true

systemctl enable --now systemd-journal-upload.service
sleep 2
if systemctl is-active --quiet systemd-journal-upload.service; then
  echo "Sending to http://$PI:$PORT. Test it: logger -p err 'walldeck test from $(hostname)'"
else
  echo "systemd-journal-upload did not start:"; journalctl -u systemd-journal-upload -n 20 --no-pager
  echo "On RHEL with SELinux, also check: ausearch -m avc -ts recent | grep journal"
  exit 1
fi
