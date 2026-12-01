#!/bin/sh
# /usr/local/bin/walldeck-kiosk: Chromium on the TV page, with nothing that can pop up.
# The profile lives in /tmp (tmpfs) so the SSD isn't written all day and a crash leaves
# no "restore pages?" bubble behind.
URL="${WALLDECK_URL:-http://localhost:8080/tv/}"
# wait for walldeck so the first paint isn't an error page
for _ in $(seq 1 30); do
  curl -fs -o /dev/null "http://localhost:8080/healthz" && break
  sleep 1
done
PROFILE="$(mktemp -d /tmp/walldeck-chromium.XXXXXX)"
exec chromium \
  --kiosk "$URL" \
  --user-data-dir="$PROFILE" \
  --ozone-platform=wayland \
  --noerrdialogs \
  --disable-infobars \
  --disable-session-crashed-bubble \
  --disable-features=Translate,MediaRouter \
  --no-first-run \
  --password-store=basic \
  --check-for-update-interval=31536000 \
  --overscroll-history-navigation=0 \
  --disk-cache-dir=/dev/null
