# walldeck

The homelab's wall TV: server health, errors from every machine, GitHub, sports and
news on one always-on screen. Runs on a Raspberry Pi behind the TV, and just as well on
a desk machine for development. Plan: [docs/plans/2026-12-01-wall-tv-dashboard.md](docs/plans/2026-12-01-wall-tv-dashboard.md).

Status: every panel from the plan (servers, errors from every machine, sports, GitHub, news) plus phase 8's hardening (burn-in guard, nightly reload, dead-man ping, backups). Night dimming is set aside for now.

## Try it on your own machine

Needs Rust (stable, 1.88+). No Pi or other servers required.

```sh
# Made-up hosts: a warning, a down host, stale data and failing SSH stats
cargo run -p walldeck -- serve --demo --web-dir crates/walldeck/web
# ...or everything fine (--demo calm), or a full 12-host grid (--demo many)

# Real checks against this machine (and two deliberately broken hosts)
cargo run -p walldeck -- serve --config walldeck.dev.toml --web-dir crates/walldeck/web
```

Open <http://127.0.0.1:8080/tv/>. With `--web-dir`, edits to `crates/walldeck/web/`
show on a browser reload without rebuilding. Edits to the config file apply within
2 seconds; a mistake keeps the last good config running and shows a red line on the page.

For a TV-like view, open it fullscreen at 1920×1080 (F11), or
`firefox --kiosk http://127.0.0.1:8080/tv/`.

## Tests

```sh
cargo test                                  # Rust: config, checks, state rules, API
node --test crates/walldeck/web/*.test.js   # page logic: summaries, tiles, layout, settings
```

## Settings

Open `/settings` (e.g. <http://127.0.0.1:8080/settings>, or `http://pi-manager:8080/settings`
from your desk) to change everything without editing files:

- **Wall**: title, text size (for viewing distance), 12/24-hour clock, how wide the
  servers panel is, and which panels show in which order.
- **Servers**: add, remove and reorder machines; address, how stats are collected, SSH
  user and port, ports and web addresses that must answer, ping on or off.
- **Errors**: which journals to follow, how long to keep history, check-ins (with the
  `curl` line each job should run).
- **Sports**: teams, where their data comes from, leagues (common ones in a list, any
  ESPN league by path), polling and how long results stay up.
- **Advanced**: check timings, warning thresholds, listen address.

Saving checks the whole config first; a mistake is listed and nothing is written. A good
save writes `walldeck.toml` (keeping the previous one as `walldeck.toml.bak`) and the wall
updates within about 2 seconds. Comments in a hand-written file are not kept on save.
Saving needs `WALLDECK_TOKEN` when one is set, otherwise it only works from the walldeck
machine itself. In `--demo` the page is read-only.

## Errors

walldeck follows journals with `journalctl` and keeps priority err or worse plus failed
units, grouped by host, source and message (numbers, ids, times and addresses ignored),
so a crash loop is one line with a count. Groups live in SQLite for 30 days.

- **On your own machine** with `walldeck.dev.toml`: `logger -p err "test"` shows up on
  the wall within a second; `dev-job` shows a missed check-in after 4 minutes.
- **On the Pi**: `sudo sh deploy/pi-journal-remote.sh`, set `journals = ["local", "remote"]`,
  then on each CachyOS / RHEL machine `sudo sh deploy/send-errors.sh <pi name or IP>`.
- **Scripts and cron jobs**: `deploy/walldeck-run <name> -- <command>` reports failures
  (and checks in on success when a `[[checkin]]` has that name).

A new group stays on the wall until acknowledged, or until 24 h pass without a repeat.
Acknowledged groups come back only if they repeat after an hour of quiet; muted groups
never show. Browse and acknowledge at `/admin`, or:

```sh
walldeck errors [--all] [--url http://pi-manager:8080]
walldeck ack <id>     walldeck mute <id>     walldeck unmute <id>
```

Writes (ingest, check-ins, ack) need `Authorization: Bearer $WALLDECK_TOKEN` when
`WALLDECK_TOKEN` is set on the server; with no token, only the same machine may write.

## Sports

Teams live in `[[sports.team]]` (see `walldeck.example.toml`): the next game for each,
a live score while one is on, and the result for 12 hours. The soonest or live game gets
the big card. Polled hourly, every minute around game time. Logos are cached next to the
error database and served from `/logos/`, so the TV never loads anything from outside.

- **NFL, NBA, MLB, NHL, soccer**: ESPN's public site API, no key. It is undocumented, so
  if it changes only `crates/walldeck-core/src/sports/espn.rs` needs updating.
  `cargo test -p walldeck-core live_espn -- --ignored --nocapture` checks it against the
  real thing.
- **Counter-Strike (Team Spirit)**: PandaScore. Make a free account at pandascore.co and
  put `PANDASCORE_TOKEN=...` in `/etc/walldeck/env` (or export it for local runs). Without
  it the team's line says a token is needed. The PandaScore parser is written from their
  documentation and hasn't been checked against a live response yet.

## GitHub

`[[github.repo]]` entries (or the GitHub section in `/settings`) list repos to watch. For
each, walldeck takes the latest run of every workflow on the main branch (pull-request
runs ignored) and shows the worst: a failing workflow turns the top line amber with
"CI failing" and names the commit. With a token it also shows pull requests waiting for
your review (and the oldest one) and your own open PRs.

- **Without a token**: public repos only, checked at most every 10 minutes. GitHub allows
  60 anonymous requests an hour and counts even "unchanged" answers.
- **With `GITHUB_TOKEN`**: a fine-grained, read-only token (Actions: read, Pull requests:
  read, for the repos you list). Checked every `poll_seconds` (default 2 minutes), with
  ETags so unchanged answers are cheap.

`cargo test -p walldeck-core live_github -- --ignored --nocapture` checks it against
GitHub for real (anonymous, 2 requests).

## News

`[[news.feed]]` entries (or the News section in `/settings`): any RSS or Atom feed, with a
topic (tech, AI, Linux, security) and optional keywords to keep or skip. walldeck keeps
the newest `per_feed` headlines from each, drops anything older than `max_age_hours`,
shows a story carried by several feeds once ("Phoronix +1") and lifts it up, then pages
through the list every `rotate_seconds`. The example config starts with eleven feeds,
all checked working on 1 Dec 2026; CISA is filtered to Known Exploited Vulnerabilities
and Emergency Directives.

`cargo test -p walldeck-core live_news -- --ignored --nocapture` fetches every feed in the
example config.

## Running unattended

- **Burn-in guard**: the whole picture moves to the next point on a 4 px circle every 10
  minutes (`display.pixel_shift`, on by default), and news pages turn every few seconds.
- **Nightly reload**: the page reloads itself at 04:30 local to clear browser leaks, and
  whenever walldeck restarts.
- **Dead-man ping**: `[deadman] url` points at an outside check (healthchecks.io, an
  Uptime Kuma push monitor). walldeck pings it every minute; when the wall box dies the
  pings stop and that service tells you.
- **Backups**: `[backup] dir` gets a dated folder each day with `walldeck.toml` and a
  consistent copy of the error database; the newest `keep` (7) stay.
- A failing ping or backup shows quietly in the footer, in amber.

## Layout

Panels keep fixed places so the eye learns them: servers on the left, errors and sports
on the right. GitHub or news on its own goes under the servers; with every panel on, the
wall uses three columns (servers | errors over GitHub | sports over news), because five
full-size panels don't fit 1080 rows otherwise.

## Commands

| Command | Does |
| --- | --- |
| `walldeck serve [--demo [calm\|mixed\|many]] [--listen ADDR] [--web-dir DIR]` | Run collectors and serve the page and API |
| `walldeck check-config` | Check the config and list mistakes |
| `walldeck init [--force]` | Write the example config |
| `walldeck errors [--all]`, `ack`, `mute`, `unmute <id>` | Browse and handle error groups |

Config: `--config`, then `$WALLDECK_CONFIG`, then `~/.config/walldeck/walldeck.toml`.
See `walldeck.example.toml` for every option.

## API

| Endpoint | |
| --- | --- |
| `GET /api/state` | The whole state as JSON |
| `GET /api/events` | Server-Sent Events: `state` on connect and after every change, `ping` every 10 s |
| `GET /tv/` | The TV page |
| `GET /healthz` | `ok` |
| `GET /api/errors[?all=true]` | Error groups, newest first |
| `POST /api/errors/<id>/ack\|mute\|unmute` | Handle a group (token) |
| `POST /api/ingest` | `{host, source, message, level?}` from scripts (token) |
| `POST /api/checkin/<job>[?status=fail]` | A job reporting in; body = failure message (token) |
| `GET /admin` | Desk page to browse and acknowledge errors |
| `GET /settings` | Desk page to change every setting |
| `GET /api/config` | The running config as JSON |
| `POST /api/config` | Save a whole config (token); `400 {problems}` when it isn't valid |
| `GET /logos/<file>` | Cached team logos |

## Metrics over SSH

Hosts with `metrics = "ssh"` (the default) are measured with one `ssh` call that must
log in by key with no prompt: test with `ssh -o BatchMode=yes user@host true`.
`metrics = "local"` measures the machine walldeck runs on.

## Running on the Pi

```sh
cross build --release --target aarch64-unknown-linux-gnu -p walldeck   # or cargo build on the Pi
sudo install -m 755 target/aarch64-unknown-linux-gnu/release/walldeck /usr/local/bin/
sudo useradd --system --home /var/lib/walldeck walldeck
sudo install -d -o walldeck -g walldeck -m 750 /etc/walldeck      # walldeck saves settings here
sudo install -m 640 -o walldeck -g walldeck walldeck.example.toml /etc/walldeck/walldeck.toml   # set listen = "0.0.0.0:8080"
sudo cp deploy/walldeck.service /etc/systemd/system/ && sudo systemctl enable --now walldeck
```

For SSH metrics, the `walldeck` user needs its own key in `/var/lib/walldeck/.ssh/`.

Then the kiosk, so the TV boots straight into the page (Chromium inside `cage`, untested
on the Pi so far):

```sh
sudo apt install cage chromium fonts-noto-core
sudo useradd --create-home --groups video,render,input kiosk
sudo install -m 755 deploy/kiosk.sh /usr/local/bin/walldeck-kiosk
sudo install -m 644 deploy/pam-cage /etc/pam.d/cage
sudo cp deploy/walldeck-kiosk.service /etc/systemd/system/
sudo systemctl set-default graphical.target && sudo systemctl enable --now walldeck-kiosk
```

The page reloads itself when walldeck restarts, so an upgrade needs no touch on the TV.

## Code layout

- `crates/walldeck-core`: config, checks, metrics, state, collectors. No HTTP or UI.
- `crates/walldeck`: the binary, HTTP server and the page in `web/`.

Parts are borrowed from labdeck (metrics snippet and parser, SSH runner,
config watcher). Licensed GPL-3.0-or-later, like labdeck.
