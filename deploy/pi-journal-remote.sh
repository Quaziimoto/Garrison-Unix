#!/bin/sh
# Run once on the Pi (as root): receive other machines' journals over HTTP on port 19532
# and let walldeck read them. Untested on a Pi so far; check `systemctl status
# systemd-journal-remote.socket` afterwards.
#
# HTTP is unencrypted: fine on a home LAN behind your router, not across the internet.
set -eu
[ "$(id -u)" -eq 0 ] || { echo "run as root (sudo)"; exit 1; }

apt-get install -y systemd-journal-remote

bin=""
for d in /usr/lib/systemd /lib/systemd; do
  [ -x "$d/systemd-journal-remote" ] && bin="$d/systemd-journal-remote" && break
done
[ -n "$bin" ] || { echo "systemd-journal-remote binary not found"; exit 1; }

# The stock unit expects HTTPS certificates; switch it to plain HTTP on the LAN.
mkdir -p /etc/systemd/system/systemd-journal-remote.service.d
cat > /etc/systemd/system/systemd-journal-remote.service.d/http.conf <<CONF
[Service]
ExecStart=
ExecStart=$bin --listen-http=-3 --output=/var/log/journal/remote/
CONF
mkdir -p /var/log/journal/remote
chown systemd-journal-remote:systemd-journal-remote /var/log/journal/remote 2>/dev/null || true

# Keep received journals to a few GB.
mkdir -p /etc/systemd/journal-remote.conf.d
cat > /etc/systemd/journal-remote.conf.d/walldeck.conf <<CONF
[Remote]
MaxUse=4G
CONF

# walldeck reads the journals as its own user.
if id walldeck >/dev/null 2>&1; then
  for g in systemd-journal systemd-journal-remote; do
    getent group "$g" >/dev/null && usermod -aG "$g" walldeck
  done
fi

systemctl daemon-reload
systemctl enable --now systemd-journal-remote.socket
systemctl restart systemd-journal-remote.service 2>/dev/null || true
echo "Listening on port 19532. In walldeck.toml set: [errors] journals = [\"local\", \"remote\"]"
echo "Then run deploy/send-errors.sh <this Pi's name or IP> on every other machine."
