# Caretaker: a local AI that keeps the homelab stable

> Renamed 2026-12-03: walldeck is now Garrix. Read walldeck names here by the name map in docs/superpowers/plans/2026-12-03-garrix-rename.md.

Date: 2026-12-02. Status: approved by the owner 2026-12-02.

## Intent

Keep the homelab running with as little of the owner's attention as possible. A small
local model (Qwen3.5-2B) lives on the Pi next to walldeck. When walldeck notices a
problem, the model investigates it on the affected machine, applies a fix from a short
list of safe fixes when one fits, checks that the fix worked, and writes a short recap.
It does not narrate as it goes. The owner reads recaps on the wall and can talk to it from their main
machine.

Success: fewer problems reach the owner, and the ones that do arrive already diagnosed,
with what was tried.

## Goals

- Investigate every problem walldeck already detects (host warn/down, new error groups,
  failed units, missed or failed check-ins) without being asked.
- Fix the common, low-risk cases on its own: restart a failed service, free disk space
  from logs and package caches, rerun a job that missed its check-in.
- Hand everything else to the owner as a recommendation in the recap.
- A short recap per incident and a daily summary, on the wall and from the CLI.
- Chat from the main machine: `walldeck ask "..."` and a chat box on the settings page.

## Non-goals

- Editing config files, installing updates, rebooting machines, or any fix outside the
  list (owner chose "safe fixes on its own, everything else to you").
- The model watching machines continuously. walldeck's checks stay the trigger.
- Internet access for the model, or a general-purpose assistant.
- Sending recaps off the wall (email, phone push). Possible later; not in this build.

## Anti-goals (failure even if it "works")

- The caretaker causes an outage, or makes one worse by retrying a fix.
- The model can run anything that isn't on the list, through any path, including if the
  Pi itself is taken over.
- The model's CPU and memory use degrade the wall or walldeck's own checks.
- Recaps state things that did not happen (an invented fix or result).
- Noise: recaps for every blip, so the owner stops reading them.

## Constraints

- Raspberry Pi 5 with 8 GB RAM (confirmed 2026-12-02). It also runs Chromium for the
  kiosk and `walldeck serve`.
- Machines: CachyOS/Arch, RHEL 9, Debian-family, all systemd (same set as
  `deploy/send-errors.sh`).
- walldeck is Rust (edition 2024, 1.88+), one binary released for x86_64 and arm64; page
  in plain JS under `crates/walldeck/web` with `node --test` tests.
- walldeck already reaches hosts over SSH with BatchMode keys for metrics
  (`walldeck-core/src/remote.rs`), stores error groups and check-ins in SQLite
  (`errors/store.rs`), and has a token for writes (`server.rs`). `GET /api/state` is
  unauthenticated on the LAN.

## Approaches considered

**How the model runs** (my call):
- *Separate llama.cpp server process* (chosen): `llama-server` as its own systemd unit
  with an OpenAI-compatible chat API on 127.0.0.1. A model crash or OOM cannot take down
  walldeck or the wall, and its CPU and memory can be capped.
- Model built into walldeck (llama.cpp Rust bindings): one fewer process, but a model
  fault becomes a walldeck fault. Rejected for stability.
- Ollama: easy, but another daemon with its own update and model-store behavior on a
  box where stability is the point. Rejected.

**What an outpost is** (owner picked 1):
1. *Locked-down SSH command* (chosen). Each machine gets `walldeck outpost` and a
   dedicated SSH key that can run only that program. The list of allowed actions is
   enforced on the machine itself. No new ports; builds on the existing SSH setup.
   Cost: one setup step per machine, and SSH latency per call.
2. Always-running agent with its own HTTP API: faster, can watch continuously, but one
   more service and open port per machine. Rejected for stability.
3. Plain SSH plus sudo rules, no outpost program: least work, but the allowed list lives
   only on the Pi, so a compromised Pi gets a broad key. Rejected.

**How much it fixes on its own** (owner picked 2): safe fixes on its own, everything else
recommended. Rejected: recommend-only (owner still does the work) and broad fixes
(config edits, updates, reboots; one bad call takes a machine down).

**Retraining the model** (my call): none at first. A tight system prompt, a small tool
list and short tool outputs. Fine-tuning (LoRA, done off the Pi) is a later phase, only
if the evaluation set below shows the plain model failing in ways a prompt can't fix.

## Design

### 1. The model service (Pi)

- `walldeck-model.service`: `llama-server` with a Qwen3.5-2B GGUF (Q4_K_M or similar),
  bound to 127.0.0.1 only, tool calling enabled (`--jinja`), thinking mode off for speed.
  *verify*: llama.cpp's support for Qwen3.5's tool-call template, and an arm64 build
  source (release binary or built by install.sh).
- Resource limits in the unit: `MemoryMax` (about 3 GB), `Nice=10`, `CPUWeight` low,
  threads one fewer than cores, so the kiosk and walldeck's checks win under load.
- Context kept small (about 8k tokens). Prompt processing on a Pi CPU is the slow part,
  so every tool output is capped and summarized by the outpost, not by the model.
- If the service is down, walldeck runs exactly as today and the caretaker panel says
  "model offline".

### 2. The outpost (each machine)

- `walldeck outpost`: a subcommand of the existing binary. The same release artifacts and
  install path are used.
- Setup with `install.sh --outpost KEY` (`--outpost-remove` to undo): creates the
  system user `walldeck-outpost`, installs the binary, adds the Pi's caretaker public key
  to that user's `authorized_keys` as
  `restrict,command="sudo -n /usr/local/bin/walldeck outpost"`, and a sudoers line allowing
  exactly that command. The Pi's key is separate from the metrics key.
- Requests arrive as one JSON object on stdin (sudo clears `SSH_ORIGINAL_COMMAND`)
  (`{"tool": "...", "args": {...}}`), are validated strictly (known tool, typed args,
  unit names match `^[A-Za-z0-9@._:-]+$`), and answer one JSON object. Anything else is
  refused and logged locally.
- Local policy `/etc/walldeck-outpost/outpost.toml` on each machine, so the machine has the final
  say: which fixes are enabled, units never to touch, cleanup floors. Built-in deny list
  regardless of policy: `sshd`, networking units, `dbus`, `systemd-*` core units,
  `walldeck*`, getty/display managers.
- Local rate limits, enforced on the machine in a small state file: same unit restarted
  at most 2 times an hour; each cleanup at most once every 6 hours.

Tools, read-only:
- `overview`: uptime, load, memory, disk per mount, failed units.
- `unit_status(unit)`: state, last exit, restart count, recent state changes.
- `logs(unit?, priority?, since?)`: at most 100 lines, deduplicated.
- `top_processes`: top 10 by CPU and by memory.
- `disk_usage(mount)`: biggest directories under a mount, depth-limited, top 15.
- `cleanup_estimate`: journal size and package cache size, and what a cleanup would free.

Tools, fixes:
- `restart_unit(unit)`: only a unit that is currently failed, or listed in the local
  policy's `restart_allow`; never a denied unit.
- `vacuum_journal`: `journalctl --vacuum-size` down to a floor from policy (default 500M).
- `clean_package_cache`: `paccache -rk2` (Arch), `dnf clean packages` (RHEL/Fedora),
  `apt-get clean` (Debian).
- `start_job(unit)`: start a oneshot service tied to a check-in. Only units named in a
  `[[checkin]]`'s `unit` and allowed by local policy.

### 3. The caretaker loop (in `walldeck serve`)

New module `walldeck-core/src/caretaker/`, started as one more collector task.

- **Triggers:** a host's status changes to warn or down; a new or reopened error group at
  err or worse; a missed or failed check-in. Triggers for the same host within 60 s are
  merged into one incident. An open incident absorbs later triggers for that host.
- **One incident at a time**, in a queue. Chat takes priority over background incidents.
- **Investigation:** the model gets the trigger, the host's state from `State`, and the
  host's recent error groups, then calls outpost tools. Limits: 8 tool calls and 5
  minutes per incident; then it must conclude.
- **Conclusion:** one of `fixed`, `recommend` (with a suggested step for the owner),
  `no_action` (transient, already recovered), `needs_you` (couldn't tell, or limits hit).
- **Verify after a fix:** after 60 s, re-check what triggered it (unit status, disk
  percent, the host check). If not better, no second fix: the incident becomes
  `needs_you`.
- **Repeat guard (on the Pi, in addition to the outpost's own limits):** the same problem
  on the same host fixed 3 times in 24 hours stops being fixed automatically and becomes
  `needs_you`. A fix that keeps being needed is the real problem.
- **Unreachable host:** no outpost to call; the incident records what walldeck saw and
  is `needs_you` if it stays down.
- **Off switch:** `[caretaker] fixes = false` turns off every fix at once (investigation
  and recaps continue); `enabled = false` turns off the caretaker. Both are in the
  settings page.

### 4. Records and recaps

- New SQLite tables in the existing store: `incidents` (host, triggers, start, end,
  outcome, recap text) and `actions` (incident or chat, time, tool, args, result,
  `auto` or `chat`). Kept 90 days.
- **Recaps are built from the action log, not from the model's memory.** The "what was
  done and what happened" lines are generated from `actions`; the model writes only the
  one- or two-sentence diagnosis and recommendation. This prevents invented fixes.
- Wall: a new `caretaker` panel (added to `display.panels`) shows open `needs_you` items
  first, then the last few recaps as one line each. Routine `no_action` incidents are
  counted, not listed, so the panel stays quiet.
- Daily summary at a configured time: counts by outcome, anything still needing the
  owner. Shown on the panel and by `walldeck recap`.

### 5. Talking to it

- `POST /api/caretaker/ask` (token required, since chat can trigger fixes), streaming
  the answer. Same tools, same limits, same log (`chat`). Fixes in chat follow the same
  list; the owner asking does not widen it.
- `walldeck ask "..."` in the CLI, using the existing `client.rs` and `WALLDECK_URL` /
  `WALLDECK_TOKEN`.
- A chat box on the settings page.
- `walldeck recap [--day]` and `walldeck incidents` for the records.

### 6. Config

```toml
[caretaker]
enabled = true
fixes = true                     # the off switch for every fix
model_url = "http://127.0.0.1:8081"
max_steps = 8
max_minutes = 5
daily_recap = "08:00"

[[host]]
name = "rhel-server"
address = "192.168.1.20"
outpost = true                   # default false; needs install.sh --outpost KEY there

[[checkin]]
name = "nightly-backup"
every_hours = 24
host = "backup-nas"
unit = "nightly-backup.service"  # lets start_job rerun it
```

### 7. Install

- `install.sh --caretaker` on the Pi: installs `walldeck-model.service`, the llama.cpp
  server, and the model file (downloaded with checksum), generates the caretaker SSH key,
  and prints the one line to run on each machine:
  `curl -fsSL .../install.sh | sudo sh -s -- --outpost KEY`.
- `install.sh --uninstall` also removes these; `install.sh --outpost-remove` on a machine
  removes the user, key and sudoers line.

### 8. Testing and evaluation

- Unit tests: outpost request validation and refusals (bad tool, bad unit name, denied
  unit, rate limit), policy parsing, trigger merging, repeat guard, recap built from the
  action log.
- Demo mode gets fake outposts and a scripted model, so the whole loop runs on a desk
  machine without a Pi or a model.
- **Evaluation set** (`crates/walldeck-core/tests/caretaker_eval/`): about 20 recorded
  scenarios (failed unit, full disk from logs, full disk from user data, missed backup,
  flapping service, host down) with the expected conclusion. Run against the real model
  with a command; the bar for turning fixes on is that it picks the right conclusion and
  never proposes a fix outside the list. This set is also the starting data if
  fine-tuning is ever needed.

### 9. Rollout (my proposal, for stability)

1. Outposts with read-only tools, and `walldeck outpost-call <host> <tool>` to test them.
2. Model service and chat, read-only. The owner can judge the 2B model's quality early.
3. Incidents and recaps with fixes turned off (`fixes = false`): it recommends only.
4. Fixes on once the evaluation set passes and a week of recommendations look right.
5. Optional: fine-tuning, only if the evaluation set shows it is needed.

## Left to the builder

- Module boundaries inside `caretaker/`, the system prompt wording, and the exact tool
  JSON schemas.
- How streaming chat is carried (SSE like `/api/events` is the obvious fit).
- Exact sizes for caps (log lines, context length) after measuring on the Pi.
- Wording and layout of the caretaker panel, following the existing panels.
