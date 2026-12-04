# Garrison-Unix (Garrix)

A wall TV for your homelab: server health, errors from every machine, GitHub CI and
pull requests, your teams' games and tech news on one always-on screen. It runs on a
Raspberry Pi behind the TV (or any Linux box), and everything is set up from a settings
page in your browser.

![The wall in demo mode](docs/screenshot.png)

## Install

On the Pi (Raspberry Pi OS 64-bit) or any Linux machine with systemd:

```sh
curl -fsSL https://raw.githubusercontent.com/Quaziimoto/Garrison-Unix/main/install.sh | sudo sh -s -- --kiosk --receive-journals
```

That downloads the release for your machine (x86_64 or arm64, checksum-verified),
starts Garrix as a service, and prints the address of the wall and of its settings
page plus the token for saving settings. Then open the settings page and add your
servers, teams, repos and feeds.

- `--kiosk`: the TV boots straight into the wall (Raspberry Pi OS / Debian).
- `--receive-journals`: other machines can send their errors here. The installer
  prints the one line to run on each of them:
  `curl -fsSL https://raw.githubusercontent.com/Quaziimoto/Garrison-Unix/main/deploy/send-errors.sh | sudo sh -s -- <this machine>`
- `--caretaker`: also set up the caretaker's local model (see "Caretaker model").
- Leave `--kiosk` and `--receive-journals` out for just the service (e.g. on a desk machine, add `--local-only`).
- Run the same command again to upgrade; your settings, token and history stay.
  `--uninstall` removes it (`--uninstall --purge` also the settings, secrets and history).
- No release for your machine, or you want the latest code: clone the repo and
  `sudo ./install.sh --from-source` (needs Rust from <https://rustup.rs>).

Optional secrets go in `/etc/garrix.env` (then `sudo systemctl restart garrix`):
`GITHUB_TOKEN` for private repos and pull requests, `PANDASCORE_TOKEN` for esports.

## Try it on your own machine (development)

Needs Rust (stable, 1.88+). No Pi or other servers required.

```sh
# Made-up hosts: a warning, a down host, stale data and failing SSH stats
cargo run -p garrix -- serve --demo --web-dir crates/garrix/web
# ...or everything fine (--demo calm), or a full 12-host grid (--demo many)

# Real checks against this machine (and two deliberately broken hosts)
cargo run -p garrix -- serve --config garrix.dev.toml --web-dir crates/garrix/web
```

Open <http://127.0.0.1:8080/tv/>. With `--web-dir`, edits to `crates/garrix/web/`
show on a browser reload without rebuilding. Edits to the config file apply within
2 seconds; a mistake keeps the last good config running and shows a red line on the page.

For a TV-like view, open it fullscreen at 1920×1080 (F11), or
`firefox --kiosk http://127.0.0.1:8080/tv/`.

## Tests

```sh
cargo test                                  # Rust: config, checks, state rules, API
node --test crates/garrix/web/*.test.js   # page logic: summaries, tiles, layout, settings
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
save writes `garrix.toml` (keeping the previous one as `garrix.toml.bak`) and the wall
updates within about 2 seconds. Comments in a hand-written file are not kept on save.
Saving needs `GARRIX_TOKEN` when one is set, otherwise it only works from the Garrix
machine itself. In `--demo` the page is read-only.

## Errors

Garrix follows journals with `journalctl` and keeps priority err or worse plus failed
units, grouped by host, source and message (numbers, ids, times and addresses ignored),
so a crash loop is one line with a count. Groups live in SQLite for 30 days.

- **On your own machine** with `garrix.dev.toml`: `logger -p err "test"` shows up on
  the wall within a second; `dev-job` shows a missed check-in after 4 minutes.
- **On the Pi**: `sudo sh deploy/pi-journal-remote.sh`, set `journals = ["local", "remote"]`,
  then on each CachyOS / RHEL machine `sudo sh deploy/send-errors.sh <pi name or IP>`.
- **Scripts and cron jobs**: `deploy/garrix-run <name> -- <command>` reports failures
  (and checks in on success when a `[[checkin]]` has that name).

A new group stays on the wall until acknowledged, or until 24 h pass without a repeat.
Acknowledged groups come back only if they repeat after an hour of quiet; muted groups
never show. Browse and acknowledge at `/admin`, or:

```sh
garrix errors [--all] [--url http://pi-manager:8080]
garrix ack <id>     garrix mute <id>     garrix unmute <id>
```

Writes (ingest, check-ins, ack) need `Authorization: Bearer $GARRIX_TOKEN` when
`GARRIX_TOKEN` is set on the server; with no token, only the same machine may write.

## Sports

Teams live in `[[sports.team]]` (see `garrix.example.toml`): the next game for each,
a live score while one is on, and the result for 12 hours. The soonest or live game gets
the big card. Polled hourly, every minute around game time. Logos are cached next to the
error database and served from `/logos/`, so the TV never loads anything from outside.

- **NFL, NBA, MLB, NHL, soccer**: ESPN's public site API, no key. It is undocumented, so
  if it changes only `crates/garrix-core/src/sports/espn.rs` needs updating.
  `cargo test -p garrix-core live_espn -- --ignored --nocapture` checks it against the
  real thing.
- **Counter-Strike (Team Spirit)**: PandaScore. Make a free account at pandascore.co and
  put `PANDASCORE_TOKEN=...` in `/etc/garrix.env` (or export it for local runs). Without
  it the team's line says a token is needed. The PandaScore parser is written from their
  documentation and hasn't been checked against a live response yet.

## GitHub

`[[github.repo]]` entries (or the GitHub section in `/settings`) list repos to watch. For
each, Garrix takes the latest run of every workflow on the main branch (pull-request
runs ignored) and shows the worst: a failing workflow turns the top line amber with
"CI failing" and names the commit. With a token it also shows pull requests waiting for
your review (and the oldest one) and your own open PRs.

- **Without a token**: public repos only, checked at most every 10 minutes. GitHub allows
  60 anonymous requests an hour and counts even "unchanged" answers.
- **With `GITHUB_TOKEN`**: a fine-grained, read-only token (Actions: read, Pull requests:
  read, for the repos you list). Checked every `poll_seconds` (default 2 minutes), with
  ETags so unchanged answers are cheap.

`cargo test -p garrix-core live_github -- --ignored --nocapture` checks it against
GitHub for real (anonymous, 2 requests).

## News

`[[news.feed]]` entries (or the News section in `/settings`): any RSS or Atom feed, with a
topic (tech, AI, Linux, security) and optional keywords to keep or skip. Garrix keeps
the newest `per_feed` headlines from each, drops anything older than `max_age_hours`,
shows a story carried by several feeds once ("Phoronix +1") and lifts it up, then pages
through the list every `rotate_seconds`. The example config starts with eleven feeds,
all checked working on 1 Dec 2026; CISA is filtered to Known Exploited Vulnerabilities
and Emergency Directives.

`cargo test -p garrix-core live_news -- --ignored --nocapture` fetches every feed in the
example config.

## Running unattended

- **Burn-in guard**: the whole picture moves to the next point on a 4 px circle every 10
  minutes (`display.pixel_shift`, on by default), and news pages turn every few seconds.
- **Nightly reload**: the page reloads itself at 04:30 local to clear browser leaks, and
  whenever Garrix restarts.
- **Dead-man ping**: `[deadman] url` points at an outside check (healthchecks.io, an
  Uptime Kuma push monitor). Garrix pings it every minute; when the wall box dies the
  pings stop and that service tells you.
- **Backups**: `[backup] dir` gets a dated folder each day with `garrix.toml` and a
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
| `garrix serve [--demo [calm\|mixed\|many]] [--listen ADDR] [--web-dir DIR]` | Run collectors and serve the page and API |
| `garrix check-config` | Check the config and list mistakes |
| `garrix init [--force]` | Write the example config |
| `garrix errors [--all]`, `ack`, `mute`, `unmute <id>` | Browse and handle error groups |

Config: `--config`, then `$GARRIX_CONFIG`, then `~/.config/garrix/garrix.toml`.
See `garrix.example.toml` for every option.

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
`metrics = "local"` measures the machine Garrix runs on.

## Caretaker outposts

The caretaker on the Pi can ask your other machines what's wrong with them and fix a
few simple things. Each machine it may reach runs a small "outpost": the Pi logs in with
its own SSH key and gets `garrix outpost`, nothing else. The outpost allows fixes by
default (see below), but the Pi asks for one only when you turn fixes on in Garrix (see
"Caretaker fixes").

**What the key can and cannot do.** The caretaker key can only run `garrix outpost`
on the machine. That program answers a fixed set of questions (overview, a unit's
status, recent logs, top processes, disk usage, what a cleanup would free) and performs
at most four kinds of fix as root, each rate-limited and within the machine's own policy
in `/etc/garrix-outpost/outpost.toml`. **Fixes are on by default:** with nothing
configured, it may restart a failed unit, vacuum the journal down to 500M and clean the
package cache. It starts a job only when that unit is listed in `start_allow`, and
restarts a still-running unit only when it is listed in `restart_allow`. Set
`fixes = false` in that file to only let it look. It cannot open a shell, run any
other command, forward ports, or change files other than through those fixes. Some units
are never restarted or started, whatever the policy says: `sshd.service`, `ssh.service`,
`networking.service`, `NetworkManager*`, `dhcpcd*`, `wpa_supplicant*`, `iwd.service`,
`connman*`, `systemd-*`, `dbus*`, `garrix*`, `getty@*`, `serial-getty@*`, `autovt@*`,
`user@*`, `display-manager.service`, `gdm.service`, `gdm3.service`, `sddm.service` and
`lightdm.service`, `ssh.socket`, `sshd.socket`, `tailscaled*`, `wg-quick@*` and `ifup@*`
(a trailing `*` matches by prefix). Only `.service` units are ever restarted: a timer,
mount or socket is refused. The outpost asks systemd what a
name really is first, so an alias of one of these is refused too. Every request is logged to the machine's journal (`journalctl -t garrix-outpost`).
It is a separate key from the one used for SSH stats.

1. On the Pi, the line to use is the one `install.sh --caretaker` printed at the end
   (it also made the key). To see it again, or to make the key by hand:

   ```sh
   # only if /var/lib/garrix/caretaker_key doesn't exist yet
   sudo -u garrix ssh-keygen -t ed25519 -N '' -C garrix-caretaker -f /var/lib/garrix/caretaker_key
   cat /var/lib/garrix/caretaker_key.pub
   ```

2. On each machine, with the line that printed (in quotes):

   ```sh
   curl -fsSL https://raw.githubusercontent.com/Quaziimoto/Garrison-Unix/main/install.sh | sudo sh -s -- --outpost "ssh-ed25519 AAAA... garrix-caretaker"
   ```

   That installs `/usr/local/bin/garrix` (checksum-verified, no service), creates the
   system user `garrix-outpost` whose `authorized_keys` forces
   `sudo -n /usr/local/bin/garrix outpost` for that key (with `restrict`), adds
   `/etc/sudoers.d/garrix-outpost` allowing exactly that one command as root, and
   writes `/etc/garrix-outpost/outpost.toml` with every setting commented out, so the
   defaults apply and fixes are on; set `fixes = false` there to only let it look.
   The `garrix-outpost` home, its `.ssh` and `authorized_keys` are owned by root (an
   existing home is fixed on re-run), so the outpost user can change neither its key nor
   the ledger directory.
   `--outpost-remove` undoes it; add `--purge` to also remove `outpost.toml`. The policy lives in its own directory, writable by root only;
   the outpost refuses every fix if the file or its directory is writable by anyone else.
   If the machine's `sshd_config` has `AllowUsers` or `AllowGroups`, add `garrix-outpost`
   there (and reload sshd), or the Pi can't log in.

3. On the Pi, set `outpost = true` on that machine's `[[host]]` in
   `/etc/garrix/garrix.toml`, then try it:

   ```sh
   sudo -u garrix garrix -c /etc/garrix/garrix.toml outpost-call <host> overview
   sudo -u garrix garrix -c /etc/garrix/garrix.toml outpost-call <host> unit_status '{"unit": "nginx"}'
   ```

   (`sudo -u garrix` because only that user can read the key.) The answer is one JSON
   object: `"ok": true` with the data, or `"ok": false` with why it was refused.

## Caretaker model

The caretaker answers questions with a small model that runs on the Pi itself:
`llama-server` (from llama.cpp) serving Qwen3.5-2B, as its own service, `garrix-model`,
listening on `127.0.0.1:8081` only. The unit caps it at 3 GB of memory, a low CPU weight
and 3 threads, so the kiosk and Garrix's checks win when the Pi is busy. If the model is
off, stopped or crashes, the wall keeps working; only the chat says the model is offline.

**The caretaker looks, and fixes only when you let it.** It reads Garrix's state and asks
the outposts questions. It changes nothing unless you turn fixes on (see "Caretaker
fixes"). Answers are slow on a Pi 5 (an estimate, not measured: roughly 10 to 60 seconds,
longer when it looks at several machines).

**Not verified yet:** the model's tool calling through llama.cpp's Qwen3.5 chat template
(`--jinja`, and `enable_thinking: false` sent with each request) has not been tried on the
real Pi. Please run the first `garrix ask` below and report what happens.

### Install it

Run the installer with `--caretaker`. Add `--kiosk --receive-journals` if you used them the
first time:

```sh
curl -fsSL https://raw.githubusercontent.com/Quaziimoto/Garrison-Unix/main/install.sh | sudo sh -s -- --caretaker
```

It installs (or upgrades) Garrix as usual and, on a first install, starts it right away, so
the wall comes up even if a caretaker step fails. It checks there is about 1.5 GB free for
the model before anything else (and stops if there is less), then:

- puts llama.cpp `b12774` in `/usr/local/lib/garrix-llama/`. The prebuilt release is
  used when the Pi's glibc is 2.38 or newer (Raspberry Pi OS trixie). On older systems
  (bookworm has glibc 2.36) it builds that same tag from source instead, which
  takes about 20 to 30 minutes on a Pi 5 and installs the build tools with `apt-get`.
  Either way it also installs `libgomp1` and `libssl3` from apt.
- downloads the Qwen3.5-2B Q4_K_M model (from unsloth on Hugging Face, about 1.3 GB) to
  `/usr/local/share/garrix-model/model.gguf`.
- installs and starts the `garrix-model` service, and waits up to 3 minutes for the model
  to load.
- makes the caretaker key, `/var/lib/garrix/caretaker_key` (as the `garrix` user).
- sets `[caretaker] enabled = true` in `/etc/garrix/garrix.toml` (as the `garrix` user,
  and only if it isn't on already) and restarts Garrix. It never touches `fixes`: they
  stay off unless you turned them on, and the summary says which.

Both downloads are checked against a pinned sha256 before they are used; a mismatch
installs nothing. A source build of llama.cpp checks the pinned git commit instead. The
last lines it prints are how to ask the caretaker something and the `--outpost` line to
run on each machine it may look at (see "Caretaker outposts").

If a step fails, Garrix itself is already installed (and running). Fix what the error says and run the
same command again: it skips what is done, upgrades what is old, and keeps the caretaker
key (the outposts trust it, so it is never replaced). If the model download is cut off,
it goes on from where it stopped: within the same run while it keeps getting further,
and on the next run otherwise (the part so far waits in
`/usr/local/share/garrix-model/model.gguf.part`). If the model doesn't start, Garrix
keeps working without it; look at `journalctl -u garrix-model -n 50`.

Then check and ask:

```sh
curl -s http://127.0.0.1:8081/health
systemctl show garrix-model -p MemoryMax -p MemorySwapMax   # 3221225472 and 0
GARRIX_TOKEN=<the token from /etc/garrix.env> garrix ask "is anything wrong?"
```

(`garrix ask` talks to `http://127.0.0.1:8080` unless you pass `--url` or set
`GARRIX_URL`. The answer streams to the terminal and the tools it used go to stderr. You
can also use the "Ask the caretaker" card on the settings page.)

### Turn it off or remove it

To turn it off: set `enabled = false` (or remove the `[caretaker]` section) in
`/etc/garrix/garrix.toml` and restart Garrix, then `sudo systemctl disable --now garrix-model`.

`sudo sh install.sh --uninstall` removes the model too: the `garrix-model` service,
`/usr/local/lib/garrix-llama/` and `/usr/local/share/garrix-model/`, along with Garrix
itself. It keeps `/etc/garrix` and `/var/lib/garrix`, and with them the caretaker key.
`--uninstall --purge` removes those as well; the outposts then no longer match a key on
the Pi, so run `--outpost-remove` on them if you are done with the caretaker.

### By hand

The same thing without `--caretaker`:

1. Get llama.cpp's `llama-server` for arm64: the Linux arm64 build from the releases page
   (github.com/ggml-org/llama.cpp) or a build on the Pi. Put the whole directory (the
   binary and its `*.so` files) in `/usr/local/lib/garrix-llama/`, and make sure
   `/usr/local/lib/garrix-llama/llama-server --version` runs. The unit starts that path.
   It needs `libgomp.so.1` and `libssl.so.3` from the system.

2. Put a Qwen3.5-2B GGUF (Q4_K_M, about 1.3 GB) at
   `/usr/local/share/garrix-model/model.gguf`, world-readable (the unit runs as a
   throwaway user, `DynamicUser`):

   ```sh
   sudo mkdir -p /usr/local/share/garrix-model
   sudo curl -fL -o /usr/local/share/garrix-model/model.gguf "<the file's download URL from Hugging Face>"
   sudo chmod 644 /usr/local/share/garrix-model/model.gguf
   ```

3. Install and start the unit:

   ```sh
   sudo cp deploy/garrix-model.service /etc/systemd/system/
   sudo systemctl daemon-reload
   sudo systemctl enable --now garrix-model
   ```

4. Turn the chat on in `/etc/garrix/garrix.toml`, then restart Garrix
   (`sudo systemctl restart garrix`):

   ```toml
   [caretaker]
   enabled = true
   ```

5. Check and ask as above. Make the caretaker key as in "Caretaker outposts".

## Caretaker incidents

With the caretaker on (`[caretaker] enabled = true`), Garrix opens an incident when
something gets worse: a host goes `warn` or `down`, a new error group at level error or
critical appears, or a warning group rises to error. For the first two minutes after
Garrix starts it only learns what is normal, so a problem that was already there does not
open one.

- Triggers for the same host within 60 seconds are one incident, and an open incident
  absorbs later triggers for its host. For 15 minutes after an incident closes, new
  triggers for that host are added to it without another look, so a flapping host or a
  storm of failures makes one item per host, not dozens.
- When more than 10 incidents are open at once, the rest are closed as "needs you" without
  a look.
- Incidents are looked into one at a time, in the order they opened. Each gets at most
  `max_steps` tool calls and `max_minutes` of model time, then the model must conclude
  (when the time runs out it gets one last minute to do so). A chat question always gets
  the model before the next investigation step, and no step holds the model for more
  than 110 seconds, so a waiting question is not turned away.
- The model reads (Garrix's state, the outposts' read tools) and ends with one of four
  outcomes: a suggestion for you, "nothing to do", "needs you", or "fixed". It changes
  something only when fixes are on; see "Caretaker fixes".
- A host that is down is closed as "needs you" without a look: there is nothing to look at.
- While the model is offline, everything waits in the queue (still merged, and still
  capped at 10), down hosts too. It is looked into, or closed, once the model is back.

The wall's caretaker panel shows what waits on you: the diagnosis of each open suggestion
or needs-you incident, the number of routine "nothing to do" incidents (counted, not
listed), the daily summary line, and whether the model is up. When the panel is short of
room, the rest becomes "+N more".

On the command line (these talk to the running Garrix like `garrix ask`; set
`GARRIX_TOKEN` as above):

```sh
garrix incidents [--days N]      # the last 7 days by default
garrix recap                     # the last 5 closed incidents
garrix recap ID                  # one incident: what it found and every tool call it made
                                 # (ok, refused, may have run, or failed: unreachable,
                                 # error, cancelled)
garrix recap --day               # the last 24 hours and what waits on you
garrix incident-done ID          # mark an incident dealt with; it leaves the panel
```

`daily_recap` (default `08:00`, in the Pi's local time) sets when the daily summary line
is written; a value that is not `HH:MM` is a config error, like any other bad setting. Recaps are built from the recorded tool calls, not
from what the model remembers; the model writes only the diagnosis and the suggestion
(each at most 300 characters). Incident and tool-call records are kept 90 days.

A suggestion is the model's, not Garrix's: error and log text from your machines reaches
the model and can steer what it suggests. Check a suggestion before running it.
`garrix recap ID` labels it `suggestion (from the model; check before running)`.

`garrix serve --demo` shows all of this with no model and no machines: the caretaker is
on with fixes on, one demo host has an outpost with canned answers, and a scripted model
plays the same turns each time. About two minutes after start a new error appears on the
web host. A minute later the model looks: the host's errors name `php-fpm.service`, which
the outpost lists as failed, so it restarts it. The panel says `checking rhel-server…` for
a minute, then Garrix finds the unit running and the incident closes as "fixed" ("Demo:
..." and a note that nothing was changed on a real machine). With fixes off, the same
incident closes with a suggestion instead. Ask the caretaker in demo mode and the scripted
model answers with a host count.

## Caretaker fixes

The caretaker can fix a few simple things itself. This is **off by default**: until you
turn it on, it only looks and suggests. Turn it on with the "Let it fix things on its
own" checkbox under Caretaker on the settings page, or in `/etc/garrix/garrix.toml`:

```toml
[caretaker]
enabled = true
fixes = true
```

No restart is needed either way. Garrix reads the switch before every step, so turning it
off stops the next fix, even in an incident already under way. With fixes on, the model may use four tools, and nothing
else:

- `restart_unit`: restart one systemd service on a machine.
- `vacuum_journal`: shrink the systemd journal to free disk space.
- `clean_package_cache`: empty the package manager's cache.
- `start_job`: run a check-in's job now, such as a missed backup. Only a unit that is a
  `[[checkin]]`'s `unit` on that same host; anything else is refused.

Every fix goes through the machine's outpost, so the outpost's own limits still apply: its
`outpost.toml` policy, its rate limits, the units it never touches (ssh, networking,
VPNs, Garrix itself and the rest listed under "Caretaker outposts"), and only `.service`
units are restarted. On top of that, the Pi refuses a fourth fix of the same kind on the
same host and unit once three have worked within 24 hours ("already fixed 3 times in 24 h; this needs the
owner"). Something that keeps breaking needs you, not another restart.

**The check after a fix.** An incident is "fixed" only when the fix held. 60 seconds after
the model is done, Garrix looks again (the panel says `checking {host}…`):

- after a restart, the unit must be `active`;
- after starting a job, the job must be running or have finished with success;
- after a journal vacuum or cache clean, every disk on that machine must be below
  `disk_warn_pct`. A different disk that is still full fails this check too. That is on
  purpose: when in doubt, Garrix asks you.

It also looks again at what opened the incident. A service that logged the error must be
`active` (a check-in's job must have run), and a disk warning must be gone. Restarting
some other service while the one that broke is still down is not "fixed".

If a check fails, the fix can't be checked, or the model said "fixed" with no fix that
worked, the incident becomes "needs you". So does a fix the 24-hour guard refused. A fix
that worked is never filed away as "nothing to do": once it holds, the incident is
"fixed". The recap lists each fix on a `Changed:` line, and `garrix recap ID` shows the
fix, the check and their results.

**How long it can take.** Once a fix is sent, Garrix lets it finish, even past
`max_minutes`. The outpost stops any call after 4 minutes. Then the model gets one last
minute to conclude, Garrix waits 60 seconds, and reads the checks (a few seconds each,
4 minutes at most). With the default `max_minutes = 5`, an incident with a fix takes
about 11 minutes at most, plus the checks.

**Fixes from chat.** With fixes on, the chat can apply the same four fixes when you ask
it to. The outposts' limits and the `start_job` rule apply; the 24-hour repeat guard does
not, and chat fixes don't count towards it. You asked, so it's your call. Each fix shows
in the chat as it happens, e.g. `· restarted nginx.service on rhel: ok`, or why it was
refused. A fix once sent always finishes, even if you close the chat or it runs out of
time; if Garrix stops before it hears back, the record says it may have run.

**Test the model first.** `garrix eval` runs 20 recorded incidents against the model and
checks each conclusion, as if fixes were on. It never touches a real machine; it only
talks to the model:

```sh
sudo -u garrix garrix -c /etc/garrix/garrix.toml eval               # all 20
sudo -u garrix garrix -c /etc/garrix/garrix.toml eval --only NAME   # just one
sudo -u garrix garrix -c /etc/garrix/garrix.toml eval --model-url http://127.0.0.1:8082
                                                                    # another model
```

A scenario passes when the outcome is one it accepts, every fix the model tried is one the
scenario allows, and a "fixed" came with a fix. A model that never concludes fails. It
prints one line per scenario and `N/20 passed`, and exits 1 unless all pass. Each
scenario gets `max_minutes` plus one last minute, so with the default of 5 a full run can
take up to about 120 minutes on the Pi. The eval and Garrix's own caretaker compete for
the one model, so run it when the caretaker is quiet, or turn the caretaker off first.

Turn fixes on only after `garrix eval` passes on the Pi and a week of suggestions on the
wall look right to you.

## What the installer sets up

For reference, or to do it by hand:

| Where | What |
| --- | --- |
| `/usr/local/bin/garrix` | the program |
| `/etc/garrix/garrix.toml` | settings (the settings page writes this; `.bak` keeps the previous one) |
| `/etc/garrix.env` | secrets, mode 600: `GARRIX_TOKEN`, optional `GITHUB_TOKEN`, `PANDASCORE_TOKEN` |
| `/var/lib/garrix/` | error history, team logos; home of the `garrix` system user |
| `/etc/systemd/system/garrix.service` | the service (`deploy/garrix.service`) |
| `/usr/local/share/garrix/` | example config and the `deploy/` scripts |
| kiosk (`--kiosk`) | a `kiosk` user, `cage` + Chromium, `/usr/local/bin/garrix-kiosk`, `/etc/pam.d/cage`, `garrix-kiosk.service` |
| journals (`--receive-journals`) | `systemd-journal-remote` over HTTP on port 19532 (`deploy/pi-journal-remote.sh`) |
| caretaker (`--caretaker`) | `/usr/local/lib/garrix-llama/` (llama.cpp and a `VERSION` file) |
| | `/usr/local/share/garrix-model/model.gguf` (the model) |
| | `/etc/systemd/system/garrix-model.service` |
| | `/var/lib/garrix/caretaker_key` and `.pub` (owned by `garrix`, the key is mode 600) |
| outposts (`--outpost KEY`, on other machines) | `/usr/local/bin/garrix`, the `garrix-outpost` user and its `authorized_keys`, `/etc/sudoers.d/garrix-outpost`, `/etc/garrix-outpost/outpost.toml` (see "Caretaker outposts") |

For SSH stats from other servers, give the `garrix` user a key
(`sudo -u garrix ssh-keygen`, then copy `/var/lib/garrix/.ssh/id_ed25519.pub` to
each server). The page reloads itself when Garrix restarts, so an upgrade needs no
touch on the TV.

Releases: pushing a tag like `v0.1.0` builds x86_64 and arm64 binaries in GitHub Actions
(`.github/workflows/release.yml`) and publishes them where `install.sh` finds them.

## Code layout

- `crates/garrix-core`: config, checks, metrics, state, collectors. No HTTP or UI.
- `crates/garrix`: the binary, HTTP server and the page in `web/`.

Parts are borrowed from labdeck (metrics snippet and parser, SSH runner,
config watcher). Licensed GPL-3.0-or-later, like labdeck.
