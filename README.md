# walldeck

The homelab's wall TV: server health, errors from every machine, GitHub, sports and
news on one always-on screen. Runs on a Raspberry Pi behind the TV, and just as well on
a desk machine for development. Plan: [docs/plans/2026-12-01-wall-tv-dashboard.md](docs/plans/2026-12-01-wall-tv-dashboard.md).

Status: phase 2, servers only.

## Try it on your own machine

Needs Rust (stable, 1.88+). No Pi or other servers required.

```sh
# Made-up hosts, including a warning and a down host
cargo run -p walldeck -- serve --demo --web-dir crates/walldeck/web

# Real checks against this machine (and two deliberately broken hosts)
cargo run -p walldeck -- serve --config walldeck.dev.toml --web-dir crates/walldeck/web
```

Open <http://127.0.0.1:8080/tv/>. With `--web-dir`, edits to `crates/walldeck/web/`
show on a browser reload without rebuilding. Edits to the config file apply within
2 seconds; a mistake keeps the last good config running and shows a red line on the page.

Press F11 in the browser for a fullscreen, TV-like view.

## Commands

| Command | Does |
| --- | --- |
| `walldeck serve [--demo] [--listen ADDR] [--web-dir DIR]` | Run collectors and serve the page and API |
| `walldeck check-config` | Check the config and list mistakes |
| `walldeck init [--force]` | Write the example config |

Config: `--config`, then `$WALLDECK_CONFIG`, then `~/.config/walldeck/walldeck.toml`.
See `walldeck.example.toml` for every option.

## API

| Endpoint | |
| --- | --- |
| `GET /api/state` | The whole state as JSON |
| `GET /api/events` | Server-Sent Events: `state` on connect and after every change |
| `GET /tv/` | The TV page |
| `GET /healthz` | `ok` |

## Metrics over SSH

Hosts with `metrics = "ssh"` (the default) are measured with one `ssh` call that must
log in by key with no prompt: test with `ssh -o BatchMode=yes user@host true`.
`metrics = "local"` measures the machine walldeck runs on.

## Running on the Pi

```sh
cross build --release --target aarch64-unknown-linux-gnu -p walldeck   # or cargo build on the Pi
sudo install -m 755 target/aarch64-unknown-linux-gnu/release/walldeck /usr/local/bin/
sudo useradd --system --home /var/lib/walldeck walldeck
sudo install -d -o root -g walldeck -m 750 /etc/walldeck
sudo install -m 640 -g walldeck walldeck.example.toml /etc/walldeck/walldeck.toml   # set listen = "0.0.0.0:8080"
sudo cp deploy/walldeck.service /etc/systemd/system/ && sudo systemctl enable --now walldeck
```

For SSH metrics, the `walldeck` user needs its own key in `/var/lib/walldeck/.ssh/`.

## Layout

- `crates/walldeck-core`: config, checks, metrics, state, collectors. No HTTP or UI.
- `crates/walldeck`: the binary, HTTP server and the page in `web/`.

Parts are borrowed from labdeck (metrics snippet and parser, SSH runner,
config watcher). Licensed GPL-3.0-or-later, like labdeck.
