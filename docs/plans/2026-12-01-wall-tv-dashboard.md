# walldeck: wall TV operations dashboard plan

Dec 1, 2026 · design and build plan

## Summary

Recommended build: a 50 to 55 inch LED-LCD TV (a cheap second-hand consumer set, treated as replaceable; never OLED), driven by an 8 GB Raspberry Pi booting from an SSD into a fullscreen browser kiosk. The Pi is also the homelab's general manager: every machine sends its errors to it, and it runs **walldeck**, a new standalone Rust service that collects server state, errors, GitHub, sports and news into one JSON state that the TV page reads.

walldeck is its own project, separate from labdeck. It borrows labdeck's collector code where that helps, but has its own repo, config and release cycle. Phase 1 puts something on the wall quickly by running the existing labdeck TUI fullscreen until walldeck's TV page is ready.

## Goals, non-goals and assumptions

The screen answers one question from across the room in under three seconds: is anything wrong, and if so, what?

**Goals**

- Show homelab server health, errors, GitHub activity, sports and chosen news feeds on one screen that never turns off.
- Collect errors from every machine in one place, the Pi, grouped so a crash loop is one line, not hundreds.
- Stay calm when all is well and make a problem impossible to miss.
- Recover on its own from power cuts, network drops and crashes, with no keyboard.
- Be its own project (walldeck), borrowing labdeck's collector code rather than depending on it.
- Show the next game for the owner's teams, and the tech news they care about, with everything customisable from one config file.

**Non-goals for now**

- Interaction on the TV itself (touch, remote navigation). It is a glance screen.
- Replacing alerting. Phone notifications stay with whatever already sends them; the TV is a second channel.
- Long-term metrics history and graphs beyond short sparklines.

**Decided (1 Dec 2026):** the Raspberry Pi drives the TV; the screen is on 24/7; the Pi also acts as a general manager that collects errors from the other machines.

**Decided (1 Dec 2026, follow-up):**

- Q1: the Pi only collects and shows errors for now. Later, a small specialised AI model may handle them, so error groups are stored as clean, structured records (host, source, unit, level, normalised message, sample lines, count, first/last seen) that a model can read without re-parsing logs. No SSH keys or agents on other machines yet.
- Q3: the Pi has 8 GB of RAM; the exact model is unconfirmed (it is a Pi 4 8 GB or a Pi 5 8 GB). Check with `cat /proc/device-tree/model` on the Pi.
- Q6: a cheap consumer LED-LCD TV, possibly second-hand, treated as replaceable. See the consumer-TV notes under Hardware.

**Decided (1 Dec 2026, second follow-up):**

- The owner handles everything physical (TV, cable length, mounting, Pi hardware); this plan covers the software.
- Night dimming is set aside for now; the night rows in this plan are deferred, not dropped.
- walldeck must run and be testable on a desk machine without the Pi: `walldeck serve --demo` (made-up hosts) and `walldeck.dev.toml` (real checks against the desk machine). Every later phase keeps a local or demo path.

**Assumptions** (each one is a guess until confirmed)

| # | Assumption | If wrong |
| --- | --- | --- |
| A1 | Home office or living space, viewed from 2 to 3 m | Screen size and font sizes change |
| A2 | The Pi has 8 GB (confirmed); Pi 5 vs Pi 4 still to check | A Pi 4 works at 1080p but leaves less headroom for Chromium plus error storage |
| A3 | Confirmed: a cheap second-hand consumer TV, replaced when it wears out | An existing consumer TV works but ages faster at 24/7; an OLED should not be used |
| A4 | labdeck's server collectors can be borrowed into walldeck largely as they are | More collector work in phase 2 |
| A5 | Confirmed: every machine is Linux with systemd (CachyOS, RHEL 9.8, a future Linux server) | n/a |
| A6 | Confirmed: collect and show only; a small AI model may act on errors later | Restarting services from the Pi needs SSH keys or agents on every machine |
| A7 | Confirmed: personal account only for now | Orgs later need a token with wider scope |
| A8 | News means RSS or Atom feeds and headlines only | Paywalled or scraped sources need extra work |
| A9 | Confirmed: walldeck is a separate Rust project | n/a |
| A10 | The free sports sources (ESPN site API, PandaScore or Liquipedia) stay usable | Swap provider behind the `SportsProvider` trait |

## Hardware

The Pi drives the TV and is the error collector, so it needs fast storage, steady power and cooling more than raw speed; the display must be rated for 24/7. Prices and power figures are approximate, from general knowledge rather than looked-up listings.

**Display**

| Option | Fits when | Watch out for |
| --- | --- | --- |
| Commercial signage display, 50 to 55 in, Samsung QB/QM or LG commercial range (recommended) | Rated and warrantied for 24/7; often has a built-in scheduler and LAN or RS-232 control for brightness | Roughly 1.5 to 2x a consumer TV of the same size |
| Consumer LED-LCD, 50 to 55 in | Budget matters more than warranty, or a spare TV already exists | Not rated for 24/7, backlight ages faster; disable eco sleep, demo mode and "no signal" auto-off |
| OLED | Not for this use | Static tiles burn in within months at 24/7 |

- Size: at 2 to 3 m, 50 to 55 in keeps 24 px text readable.
- Second-hand TV: pick an LED-LCD (never OLED or plasma), check it powers on to the last HDMI input, and test it for a few hours on a static image in the shop or at home before mounting. Expect a shorter life at 24/7; night dimming or CEC standby (see Burn-in) stretches it.
- Check before buying: HDMI-CEC, stays on with a static input, a backlight setting that can drop low at night, and a low-glare panel if it faces a window.
- Send 1920×1080 from the Pi, not 4K. The TV upscales cleanly and Chromium on the Pi stays smooth at 1080p.

**Raspberry Pi**

| Part | Recommendation | Why |
| --- | --- | --- |
| Board | Pi 5 with 8 GB; a Pi 4 with 4 GB or more works at 1080p with less headroom | Chromium, `walldeck serve` and the error store run side by side |
| Storage | NVMe SSD on an M.2 HAT (Pi 5) or a USB 3 SSD (Pi 4), and boot from it | Errors are written all day; SD cards wear out and corrupt on power loss |
| Cooling | Official Active Cooler or a fan case | 24/7 Chromium keeps the chip warm; throttling makes the page stutter |
| Power | Official 27 W USB-C supply for a Pi 5 | Under-voltage causes random freezes |
| Video | Micro-HDMI to HDMI cable on HDMI0 | The first port is the one the kiosk targets |
| Network | Wired Ethernet | Errors from other machines arrive over the network; Wi-Fi drops would lose them |

**Mounting, cabling and power**

- Either strap the Pi to the VESA bracket behind the TV with room for air, or keep it by the network switch and UPS and run a long HDMI cable (passive cables are reliable to about 5 m at 1080p).
- Use an in-wall rated power and cable kit if wires run inside the wall; never a regular extension cord in the wall.
- Power: a 55 in LED-LCD draws roughly 70 to 120 W at full brightness, about 600 to 1,000 kWh a year at 24/7; dimming at night cuts that noticeably. The Pi 5 adds about 5 to 8 W, around 50 kWh a year.
- Put the Pi on the UPS. As the error collector it should be the last thing to go down, and it can show the power event.

## Software approach

walldeck is a standalone Rust service on the Pi. It gathers server state, errors, GitHub, sports and news, keeps them in one `State`, and serves both a JSON API and the TV page. labdeck stays a separate desk tool; walldeck copies (or later shares) its collector code but does not depend on it.

**Options compared**

| Option | Effort | TV quality | Verdict |
| --- | --- | --- | --- |
| A. labdeck TUI fullscreen in a kiosk terminal (cage + foot, large font) | Hours | Fine for servers; no sports or news; terminal type is small at 3 m | Phase 1 stopgap only |
| B. walldeck: standalone Rust service + JSON API + web TV page (recommended, chosen) | 3 to 5 weekends | Full control of type, spacing, colour and graphics such as team logos | Build this |
| C. Off-the-shelf dashboard (Glance, Homepage, Grafana) fed by Uptime Kuma or Prometheus | A weekend | Good, but the look and the sports card are theirs | Fallback if walldeck stalls |
| D. A native Rust renderer (egui) on the TV | Weeks | Good, but rebuilds what a browser gives for free | Not worth it |

**Shape of walldeck**

- One Cargo workspace: `walldeck-core` (collectors, `State` with a `last_ok` timestamp and error string per source, scheduler polling each source on its own interval, no UI code) and `walldeck` (the binary).
- Server collectors start as code borrowed from labdeck (ping, TCP/HTTP checks, host metrics), adapted to walldeck's `State`.
- `walldeck serve`: an axum server on the LAN that serves `GET /api/state` (full JSON), `GET /api/events` (Server-Sent Events pushing each change), `POST /api/ingest` and `POST /api/checkin/<job>` for errors, `POST /api/errors/<id>/ack` and `/mute`, the static TV page at `/tv`, and a small desk page at `/admin` for browsing and acknowledging errors. It owns every collector, the error store and the dead-man ping.
- `walldeck` CLI subcommands for the desk: `walldeck errors`, `walldeck ack <id>`, `walldeck check-config`, all talking to the Pi's API.
- Error store: SQLite on the Pi's SSD (`rusqlite`). Each group is a structured record (host, source, unit, level, normalised message, a few sample lines, count, first and last seen, state) so a small AI model can read and triage it later without re-parsing logs. Acting on errors is out of scope for now.
- TV page: one static HTML/CSS/JS bundle, no framework, inline SVG icons (no special font needed on the Pi) and a calm palette. It renders whatever `State` says and shows its own staleness.
- Config: one `walldeck.toml` for hosts, error check-ins, GitHub repos, sports teams, news feeds, panel order and night hours. walldeck reloads it when the file changes, so customising needs no restart. Secrets (GitHub token, ingest token, any sports API key) live in an environment file readable only by the service user.

Why a browser rather than a terminal on the wall: a 55 in screen at 3 m needs 24 px+ text, proportional type, team logos, generous spacing and colour that changes only on trouble. A terminal grid fights all of that.

**Customisation (the owner chooses what shows)**

```toml
[display]
panels = ["servers", "errors", "sports", "github", "news"]   # order and which are shown
night = { start = "00:00", end = "07:00", mode = "dim" }

[[sports.team]]
name = "Cleveland Browns"; league = "nfl"
[[sports.team]]
name = "Cleveland Cavaliers"; league = "nba"
[[sports.team]]
name = "Cleveland Guardians"; league = "mlb"
[[sports.team]]
name = "Tottenham Hotspur"; league = "eng.1"   # plus cups, see Data sources
[[sports.team]]
name = "Team Spirit"; league = "cs2"

[[news.feed]]
name = "Phoronix"; url = "https://www.phoronix.com/rss.php"; topic = "linux"
```

(Field names are a sketch; the real schema is settled in phase 2.)

## Data sources

Every source is polled by `walldeck serve` on its own interval and stamped with the time of its last good read; nothing on the TV calls the internet directly. Endpoints marked *verify* come from memory and must be checked against the live API when that phase is built.

| Panel | Source | How | Poll | Notes |
| --- | --- | --- | --- | --- |
| Servers: up/down | ICMP ping and TCP/HTTP checks per host and service | Borrowed from labdeck | 15 to 30 s | Mark down only after 2 to 3 failures in a row |
| Servers: CPU, RAM, disk, temps | node\_exporter on each host | Scrape `/metrics`, keep a few minutes in memory for sparklines | 30 s | Packaged for CachyOS (Arch repos) and RHEL 9 (EPEL or the upstream binary) *verify* |
| Power | NUT (UPS), if there is one | `upsc` or the NUT protocol | 30 s | Shows on battery / runtime left |
| GitHub: CI | REST `GET /repos/{owner}/{repo}/actions/runs?branch=main&per_page=1` | Fine-grained token, read-only, personal account repos | 2 min | ETag caching; orgs can be added later by widening the token |
| GitHub: PRs | REST search `is:pr is:open review-requested:@me` and `author:@me` | Same token | 2 min | Count plus the oldest waiting PR |
| Sports: NFL, NBA, MLB, Premier League | ESPN's public site API, e.g. `site.api.espn.com/apis/site/v2/sports/football/nfl/teams/cle/schedule` (*verify*) | No key; undocumented, so wrap it behind a `SportsProvider` trait | 1 h normally; 30 s while a game is live | MLB has an official free alternative (`statsapi.mlb.com`). Fallback for all four: TheSportsDB |
| Sports: Tottenham cups | ESPN league codes for Champions/Europa League, FA Cup, League Cup (*verify*) | Same provider, several leagues for one team | As above | Without this, only league games show |
| Sports: Team Spirit (CS2) | PandaScore API (free tier, needs a token) or Liquipedia's MediaWiki API (strict rate limit, custom User-Agent, CC-BY-SA attribution) | *verify* which is simpler | 1 h; 60 s while live | HLTV has no public API; don't scrape it |
| Sports: logos | Logo URLs from the provider | Download once, cache on the SSD | On first sight | The TV never hotlinks images |
| News | RSS/Atom feeds listed in `walldeck.toml` | HTTP fetch + `feed-rs` | 15 to 30 min per feed | Keep newest 50, de-duplicate by link, drop items older than 48 h |
| Clock, weather (optional) | Local clock; Open-Meteo | No key | 15 min | Small, top right |

**Starting news feeds** (major general tech, weighted to AI, Linux and big security stories; each URL *verify*, all editable in `walldeck.toml`)

- General tech and AI: Ars Technica, The Verge, Hacker News front page (with a points threshold so only big stories appear)
- Linux: Phoronix, LWN.net headlines, 9to5Linux
- Security: BleepingComputer, The Record, Krebs on Security, CISA's Known Exploited Vulnerabilities and advisories

To keep "major" news only, each feed gets an optional keyword filter and a per-feed cap, and the panel prefers items that appear in more than one feed.

**Sports card behaviour**

- One large card for the next game across all five teams: both team logos, "vs" or "@", competition, local date and time, and a countdown.
- A strip under it with each team's next game in one line, so all five are visible at once.
- While a game is live the card shows the score and period/inning/map; after it ends it shows the final for 12 h.
- Off-season teams show "next season" in grey rather than disappearing, so positions stay fixed.

## Error collection

The Pi becomes the one place where every machine's errors land: the TV shows the newest ones in an Errors panel, and `/admin` or the `walldeck` CLI browses the history.

**What counts as an error** (proposed; see the open questions)

- journald messages at priority err (3) or worse, from any machine.
- systemd units entering the failed state.
- Docker containers exiting non-zero or restarting in a loop.
- Scripts and cron jobs that report a failure, and jobs that miss their expected check-in (a backup that didn't run).
- Kernel events worth a human: OOM kills, disk I/O errors, SMART failures.

**How errors reach the Pi**

| Path | Used for | Setup per machine |
| --- | --- | --- |
| journald forwarding: `systemd-journal-upload` on each machine to `systemd-journal-remote` on the Pi | Everything that logs to journald, including Docker with the journald log driver | Install one package, point it at the Pi, enable the service |
| HTTP push: `POST /api/ingest` with host, source, level and message | Scripts, cron jobs and apps that don't use journald | A `curl` line on failure, or a small wrapper such as `walldeck-run <command>` |
| Check-ins: `POST /api/checkin/<job>` | Backups and jobs that must run on time | One `curl` at the end of the job; the Pi raises an error when a check-in is late |
| Pull: walldeck's own collectors | Failed units and containers it already sees over SSH or APIs | Nothing beyond phase 2 |

**What the Pi does with them**

- `walldeck serve` follows the received journals and keeps only priority err and worse.
- It groups repeats by host, source and a normalised message (numbers, ids and timestamps stripped), so a crash-looping service is one line with a count.
- Groups go into SQLite on the SSD and are kept 30 days; raw received journals are capped at a few GB with `SystemMaxUse`.
- Each group is new, seen or muted. A new group pulses once on the TV and stays in the Errors panel until acknowledged from `/admin` or `walldeck ack`, or until 24 h pass without a repeat.
- Later, optional: push new groups to the owner's phone with ntfy (wall only for now).
- Later, optional: a small specialised AI model reads new groups from the store and suggests a cause or fix; it gets read access only until acting on errors is decided.
- Ingest and check-in calls carry a shared token, and the endpoints listen on the LAN only.

Full log platforms are the alternative. Loki with Grafana Alloy runs on a Pi 5 but adds a second stack to maintain, and Graylog needs more memory than a Pi has. walldeck's small store fits a glance-then-act screen; Loki is the upgrade path if full-text log search is wanted later.

## Layout

Servers get the largest zone because they are the reason to look; errors sit top right as the newest trouble, the sports card sits under them, GitHub and news share the bottom, and a status bar on top gives the one-word answer. Panel order is set in `walldeck.toml`.



**Rules for reading at 3 m** (layout designed at 1920×1080 CSS px, shown 2x on a 4K panel)

- Minimum text 24 px; tile titles 32 px; the overall status word 48 px.
- Status is always icon + colour + word (inline SVG icon, then OK / WARN / DOWN), so it reads for colour-blind viewers and in glare.
- Dark, warm-grey background, not pure black, and no large pure-white areas.
- Calm by default: when everything is fine, tiles are grey on grey with green only in the small status dot. Colour fills a tile only when it needs attention.
- Order tiles by importance, not alphabetically, and keep their position fixed so the eye learns where each host lives.
- Every panel shows the age of its data in small text ("12 s ago"); past twice its poll interval it turns amber and says "stale".

**Alert states**

| State | What the screen does |
| --- | --- |
| All OK | Top bar says "All systems normal" in muted green; everything else neutral |
| New error group | Errors panel lists it first with host, source and count; it pulses once, then stays until acknowledged or 24 h pass without a repeat |
| Warning (disk > 85 %, CI failed, cert expiring < 14 days, late check-in) | Affected tile gets an amber border and the reason in one line; top bar counts warnings |
| Down (host or service unreachable 3 checks in a row) | Tile fills red, moves into a banner across the top with how long it has been down |
| Collector itself stale | Grey diagonal hatch over the panel plus "no data since 14:02", so stale never looks healthy |
| Night, 00:00 to 07:00 (dim, chosen) | Page switches to a very dark layout, news hidden; status bar, errors, problems and a small next-game line remain |

## Reliability and burn-in

The screen must come back by itself after any failure and must never show old data as if it were current.

**Boot and recovery on the Pi** (Raspberry Pi OS Lite, 64-bit, no desktop)

- Boot from the SSD, not the SD card. Put `/tmp` and the browser cache on tmpfs to cut writes further.
- Auto-login a `kiosk` user on tty1 that starts `cage` (a single-app Wayland compositor) running `chromium --kiosk --noerrdialogs --disable-session-crashed-bubble http://localhost:8080/tv` at 1920×1080.
- `walldeck serve` and `systemd-journal-remote` run as systemd services with `Restart=always`, under their own users; secrets come from an `EnvironmentFile` with mode 600.
- The kiosk unit restarts on exit. The page reconnects to `/api/events` with backoff and reloads itself once a night to clear browser leaks.
- Enable the hardware watchdog (systemd `RuntimeWatchdogSec=15`; the Pi's watchdog tops out around 15 s) so a hard hang reboots the Pi.
- The Pi boots by itself when power returns. On the UPS, NUT shuts it down cleanly only if the battery runs out. Target: power cut to dashboard on screen in under 90 s, untouched.
- Remote access over SSH, or Tailscale if it's already in use. `unattended-upgrades` for security fixes, with reboots allowed between 04:00 and 05:00.
- Back up `walldeck.toml` and the SQLite error store to another machine every night.

**Watching the watcher**

- `walldeck serve` pings a dead-man switch (healthchecks.io, or Uptime Kuma on another host) every minute. If the dashboard box dies, the owner hears about it somewhere else.
- The page shows its own heartbeat (a small clock and "updated 3 s ago"); a frozen clock is obvious from across the room.

**Burn-in and panel life**

- At 24/7 a consumer panel's backlight wears fastest, which is why a signage display is the recommendation. Static high-contrast edges can still leave temporary image retention on any LCD, so keep the static chrome dark and low-contrast.
- Shift the whole layout by a few pixels every 10 minutes (an invisible 0 to 8 px orbit) and rotate news items so no text sits still for hours.
- Night mode instead of off: from 00:00 to 07:00 the page switches to a dim layout, and the backlight drops through the display's own schedule or a signage panel's LAN control.
- If a dark screen at night is acceptable, CEC standby from 00:00 to 07:00 (`cec-ctl --standby`, then `--image-view-on`) adds years of panel life; the Pi keeps collecting errors either way.
- Disable the TV's own energy saving that blanks a "static" image, and its motion smoothing and dynamic contrast.

## Phased build

Each phase leaves a working screen on the wall, so the project is useful after phase 1 and every later phase is an upgrade. Tick phases off as they land.

**Phase 0: decide and buy** (an evening)

- [x] Answer the open questions (1 Dec 2026)
- [ ] Check the Pi model: `cat /proc/device-tree/model`
- [ ] Find a cheap (possibly second-hand) LED-LCD TV, 50 to 55 in; test it on a static image for a few hours; check it powers on to the last HDMI input
- [ ] For the Pi: SSD (NVMe HAT on a Pi 5, USB 3 SSD on a Pi 4), cooler, official supply, HDMI cable long enough to reach from the switch, Ethernet
- [ ] Turn off the TV's eco sleep, auto-off, motion smoothing and dynamic contrast

Done when: the TV shows the Pi's console and the Pi boots Raspberry Pi OS Lite from the SSD over Ethernet.

**Phase 1: kiosk boots into today's labdeck** (an afternoon, stopgap)

- [ ] Build labdeck for 64-bit ARM, on the Pi or with `cross`
- [ ] Install `cage` and `foot`; auto-login the kiosk user into `cage foot -o font="<Nerd Font>:size=28" labdeck`
- [ ] systemd restart on exit, hardware watchdog
- [ ] SSH (or Tailscale) access from the desk

Done when: pulling the Pi's power brings the screen back in under 90 s with nobody touching it.

**Phase 2: walldeck skeleton** (1 to 2 weekends)

- [x] Cargo workspace: `walldeck-core` and `walldeck`
- [x] Borrow labdeck's server collectors into `walldeck-core`; per-source `last_ok` and error strings in `State`
- [x] `walldeck serve` with axum: `/api/state`, `/api/events` (SSE), static files
- [x] `walldeck.toml` with hot reload; `walldeck check-config`
- [x] systemd unit with `Restart=always`, own user, `EnvironmentFile` mode 600 (`deploy/walldeck.service`)
- [x] Runs on a desk machine: `--demo`, `walldeck.dev.toml`, `--web-dir` for live page edits
- [ ] Confirm against the real CachyOS and RHEL machines over SSH

Done when: `curl pi:8080/api/state` returns the same servers labdeck shows. (Verified on a desk machine 1 Dec 2026; not yet on the Pi or real hosts.)

**Phase 3: TV page v1, servers only** (a weekend)

- [x] Static page: status bar, clock, server tiles, stale handling, alert states
- [x] Page logic split into `logic.js` with Node tests; demo scenarios `calm`, `mixed`, `many` for local work
- [x] `ping` event every 10 s so the page shows "No data from walldeck" within 25 s of losing it; page reloads when walldeck restarts
- [x] Kiosk files for the Pi: `deploy/walldeck-kiosk.service`, `deploy/kiosk.sh`, `deploy/pam-cage`
- [ ] Switch the kiosk from `foot` to Chromium on `/tv` (on the Pi)
- [ ] Test from the couch: stop a server and unplug the Pi's network, check both look right

Done when: a downed host turns red within 90 s and a dead collector shows "stale", never green. (Both verified on a desk machine 1 Dec 2026: with defaults a host is red after at most ~65 s; a stale host gets a grey hatch, "STALE" and "No data since …".)

**Phase 4: error collection** (1 to 2 weekends)

- [x] Journal following via `journalctl -f -o json` (local and/or `/var/log/journal/remote`), cursor saved so restarts resume; entries older than 24 h skipped so a new sender's history can't flood the wall
- [x] Setup scripts: `deploy/pi-journal-remote.sh` (receiver, HTTP on 19532) and `deploy/send-errors.sh <pi>` (CachyOS/Arch, RHEL/Fedora, Debian), plus `deploy/walldeck-run` for scripts
- [x] `/api/ingest` and `/api/checkin/<job>` with `WALLDECK_TOKEN` (or same-machine only when unset); expected check-ins in `walldeck.toml`
- [x] Grouping, structured SQLite records (AI-ready), 30-day retention, new / seen / muted; acknowledged groups return only after an hour of quiet
- [x] Errors panel on the TV (pulses once for new groups); `/admin` page and `walldeck errors` / `ack` / `mute` / `unmute`
- [ ] Run the setup scripts on the Pi, CachyOS and RHEL machines (RHEL SELinux and journal-upload state seeding are *verify*)

Done when: `logger -p err test` on any machine shows on the wall within 30 s as one grouped line, and a skipped check-in shows as an error. (Verified on a desk machine 1 Dec 2026 with the local journal; the remote path waits for the Pi.)

**Phase 5: sports panel** (a weekend)

- [x] Providers as separate parse modules (simpler than a trait for two); ESPN for Browns, Cavaliers, Guardians and Tottenham (league plus cups, `?fixture=true` for soccer), verified live 1 Dec 2026
- [x] CS2: PandaScore (needs a free token). Liquipedia was checked and ruled out: its team pages list results and upcoming tournaments but no upcoming match times
- [ ] Check the PandaScore parser against a real response once a token exists
- [x] Logo cache on the SSD (dark-background variants); next-game card, five-team strip, live score and final states
- [x] Teams editable in `walldeck.toml`

Done when: all five teams show their next game with logos and correct local times, and a live game updates its score within a minute.

**Settings GUI** (added 1 Dec 2026 on request: more configuration and customization)

- [x] `/settings` desk page edits every option in `walldeck.toml`; server validates, backs up to `.bak`, writes atomically; hot reload applies it
- [x] New display options: text size, 12/24-hour clock, servers panel width
- [x] Same write rule as other changes: `WALLDECK_TOKEN`, or same-machine only; read-only in demo
- [ ] On the Pi: config dir owned by the walldeck user (`ReadWritePaths=/etc/walldeck` is in the unit)

**Phase 6: GitHub panel** (an evening or two)

- [x] Read-only token in the environment file (optional: public repos work without it, polled every 10 min); repo list in `walldeck.toml` and `/settings`
- [x] CI status per repo (latest run of each workflow on the main branch, PR runs ignored, worst wins) and PRs waiting on you; ETag caching. Verified against api.github.com 1 Dec 2026
- [x] Failing CI counts in the top line; GitHub sits under the servers until news needs the bottom row
- [ ] Try it with a real token and repos

Done when: a failed Actions run on main shows on the wall within 3 minutes.

**Phase 7: news panel** (an evening or two)

- [x] Starting feeds in `walldeck.example.toml` (eleven, verified live 1 Dec 2026) and editable in `/settings`; fetch, filter (include/exclude keywords), de-duplicate (link and title), age out, lift stories several feeds carry
- [x] Rotating headline list with topic tag, source and age (the page turns from the clock)
- [ ] Hidden at night (with phase 8's night mode)
- Layout change: with all five panels on, three columns (servers | errors over GitHub | sports over news); the plan's bottom row didn't fit 1080 rows beside the sports card. Teams gained an optional short `label` for the narrower column

Done when: a new post in any listed feed appears within its poll interval and nothing older than 48 h stays.

**Phase 8: hardening and polish** (ongoing)

- [ ] Night dim (set aside, 1 Dec 2026)
- [x] Pixel-shift orbit (4 px circle, every 10 min, switchable in settings), nightly page reload at 04:30
- [x] Dead-man ping to an outside check (`[deadman] url`); daily backup of config and error store (`[backup] dir`, keep 7, SQLite `VACUUM INTO` for a consistent copy); failures in the footer
- [ ] Set up a healthchecks.io (or Uptime Kuma) check and a backup share on the Pi
- [ ] Optional later: ntfy phone push, weather, UPS, a small AI model reading the error store

Done when: a week passes with no manual touch and every induced failure was visible on screen.

## Decisions and open questions

**Answered on 1 Dec 2026**

| # | Question | Answer |
| --- | --- | --- |
| Q1 | Collect errors or act on them? | Collect and show only. A small specialised AI model may handle errors later, so records are stored AI-ready. |
| Q2 | Which machines send errors? | All Linux: CachyOS and RHEL 9.8, plus possibly another Linux server later. |
| Q3 | Which Pi? | 8 GB RAM; model (Pi 4 or Pi 5) to be checked. |
| Q4 | Phone alerts? | Wall only for now; ntfy stays an optional later step. |
| Q5 | Night behaviour? | Dim, not off. |
| Q6 | Display? | A cheap consumer TV, possibly second-hand, replaced when needed. |
| Q7 | Placement? | Pi next to the network switch, moderate-length HDMI cable to the TV. |
| Q8 | Relationship to labdeck? | Its own project (walldeck); code can be borrowed from labdeck. |
| Q9 | GitHub scope? | Personal account only, may widen later. |
| Q10 | Content? | Customisable. Sports: Browns, Cavaliers, Guardians, Tottenham Hotspur, Team Spirit (CS2), with an upcoming-game graphic. News: major general tech, especially AI, Linux and major cybersecurity. |

**Still open (small, can be decided during the build)**

1. Pi model, which decides the SSD route.
2. Is the TV's distance from the switch under about 5 m? Longer than that needs an active or fibre HDMI cable.
3. Does a UPS exist? If not, the Power row and NUT steps are dropped.
4. Tottenham: league games only, or cups and European games too?
5. Should "dim" also lower the TV's backlight? A cheap TV can rarely be dimmed from the Pi, so dim mode means a much darker page unless the TV has its own schedule.
