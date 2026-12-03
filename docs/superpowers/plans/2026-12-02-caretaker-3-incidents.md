# Caretaker part 3: incidents, records and recaps (recommend-only) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** When walldeck notices a problem, the caretaker looks into it on its own (read-only), records what it checked, and leaves a short recap and, where useful, a suggested step for the owner, on the wall and from the CLI.

**Architecture:** One more collector task, `caretaker::runner::follow_caretaker`, diffs `State` for triggers, merges them per host into incidents (SQLite), and runs one investigation at a time through the same model and read-only toolbox as chat, ending with a `conclude` tool call. Every tool call (incident or chat) goes to an `actions` table; recaps are built from that table by code, and the model writes only the diagnosis and suggestion. Chat keeps priority over background work. A scripted model and fake outposts make the whole loop run in `serve --demo`.

**Tech Stack:** Rust (edition 2024, 1.88+), tokio, axum, rusqlite, serde; plain JS page with `node --test`.

**Spec:** `docs/superpowers/specs/2026-12-02-caretaker-design.md`, sections 3, 4, 5 (records CLI, chat log), 8 (demo model). Builds on parts 1 and 2 (merged).

**Scope change from the spec's 4-part split, for the owner to confirm:** this part is **recommend-only**. Fixes from incidents (the `fixes` switch, verify-after-fix, the repeat guard, the `fixed` outcome) and the evaluation set move to part 4. The installer (`install.sh --caretaker`) becomes part 5. Reason: the spec's rollout step 3 runs with fixes off anyway, and keeping fix wiring out of this branch means nothing here can change a machine.

## Global Constraints

- Read-only. No code path in this part sends a fix request (`restart_unit`, `vacuum_journal`, `clean_package_cache`, `start_job`) to an outpost. The model is never offered a fix tool.
- Stability first: the caretaker must never slow walldeck's checks or the wall. No Hub lock is held across an `.await`; investigations run in their own task; chat has priority for the model (one permit, `Hub::model_gate`).
- Triggers for the same host within **60 s** are one incident; an open incident absorbs later triggers for its host. One investigation at a time. Limits per incident: `max_steps` (default 8) tool calls and `max_minutes` (default 5) minutes, counting only time spent holding the model, then it must conclude.
- Outcomes in this part: `recommend`, `no_action`, `needs_you`. (`fixed` is part 4.)
- Records are kept **90 days**.
- Recaps are built from the `actions` table, never from the model's memory; the model writes only the diagnosis (≤300 chars) and the suggestion (≤300 chars).
- Routine `no_action` incidents are counted on the wall, not listed.
- `[caretaker] enabled = false` (the default) turns off chat and incidents alike; nothing new runs.
- Every new file starts with `// SPDX-License-Identifier: GPL-3.0-or-later`; `cargo clippy --locked --all-targets -- -D warnings` and `cargo fmt --check` clean; `node --test crates/walldeck/web/*.test.js` green.
- Commit messages end with a blank line then `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Never push. Never run `sudo` or `install.sh` with a real key.

## Review Focus

1. **A flapping host** (ok → warn → ok → warn every few minutes). Expected: one incident per open period, not a queue full of them; the test `flapping_host_makes_one_incident_while_open` (Task 4) pins it.
2. **Restart of walldeck or a config reload mid-investigation.** Expected: no incident stays "running" forever; it closes as `needs_you` with "not finished: walldeck restarted or its config changed". Test `interrupted_incidents_are_closed` (Task 2).
3. **Twenty problems at once** (a switch dies and every host goes down). Expected: at most 10 open incidents; the rest are recorded as `needs_you` without the model, and the wall still says how many. Test `too_many_open_incidents_skip_the_model` (Task 4).
4. **The owner chatting while an incident runs.** Expected: the chat gets the model within one model turn, not after the whole incident; the incident's time limit doesn't count the wait. Test `chat_gets_the_model_between_incident_turns` (Task 6).
5. **The model never calls `conclude`, or calls it with junk.** Expected: the incident still closes, as `needs_you`, with the recap listing what was checked. Tests `no_conclusion_means_needs_you` and `bad_conclude_gets_an_error_then_retries` (Task 5).

---

### Task 1: Outpost follow-ups from part 1

The "Before part 3" list in `docs/superpowers/plans/2026-12-02-caretaker-1-followups.md`.

**Files:**
- Modify: `crates/walldeck-core/src/outpost/fix.rs`, `crates/walldeck-core/src/outpost/exec.rs`, `crates/walldeck/src/main.rs` (the `outpost()` fn)
- Modify: `docs/superpowers/plans/2026-12-02-caretaker-1-followups.md` (strike the done items)

**Interfaces:**
- Produces: fix responses carry the resolved unit name in `data.unit` (e.g. `"nginx.service"` when asked for `"nginx"`); nothing else changes for callers.

- [ ] **Step 1: Write failing tests**
  - `fix.rs`: `restart_reports_resolved_unit` — with the fake exec answering `systemctl show -p Id -p Names --value nginx` with `nginx.service\nnginx.service`, a `restart_unit {"unit":"nginx"}` response has `data.unit == "nginx.service"`, and the local journal line (captured through the existing log seam) names `nginx.service`.
  - `fix.rs`: `rate_limited_request_runs_nothing` — with the ledger already at the limit for `vacuum_journal`, the fake exec records **zero** calls (today the "before" size probe runs first).
  - `exec.rs`: `timeout_kills_the_process_group` (unix, `#[ignore]`-free, uses `sh -c 'sleep 30 & sleep 30'` with a 200 ms timeout) — after the call returns, no process with the test's marker argument is left (check with `pgrep -f`); skip with a printed note if `pgrep` is missing.
  - `crates/walldeck/tests/outpost_cli.rs`: `outpost_gives_up_on_silent_stdin` — spawn `walldeck outpost` with a stdin pipe that is held open and never written; within 12 s it prints one JSON line with `"ok":false` and an error containing `no request within 10 s`.
- [ ] **Step 2: Run them; they fail.** `cargo test --locked -p walldeck-core outpost:: && cargo test --locked -p walldeck --test outpost_cli`
- [ ] **Step 3: Implement**
  - Resolved unit: the policy check already resolves aliases; carry the resolved Id through to the response's `data.unit` and to the journal line.
  - Ledger first: in `handle`, take the ledger slot before any read-only "before" probe. A refused request runs no program.
  - Process group: in `SystemExec::run`, spawn with `process_group(0)`; on timeout send `SIGKILL` to `-pgid` (via `libc::kill`), then reap.
  - Stdin deadline: read stdin on a blocking thread and wait at most `STDIN_DEADLINE = Duration::from_secs(10)`; on expiry answer `Response::error("no request within 10 s")` and exit 0.
- [ ] **Step 4: Run the tests; they pass.** Same commands, then the full `cargo test --locked`.
- [ ] **Step 5: Commit** — `outpost: resolved unit names, ledger before probes, stdin deadline, kill process groups`

### Task 2: Incident and action records

**Files:**
- Create: `crates/walldeck-core/src/caretaker/records.rs`
- Modify: `crates/walldeck-core/src/errors/store.rs` (make `db` `pub(crate)`; append the new tables to `SCHEMA`), `crates/walldeck-core/src/caretaker/mod.rs`, `crates/walldeck-core/src/collect/maintenance.rs` (prune)

**Interfaces:**
- Produces (in `caretaker::records`):
  - `pub const KEEP_DAYS: u64 = 90;`
  - `#[serde(rename_all = "snake_case")] pub enum Outcome { Recommend, NoAction, NeedsYou }` with `as_str()` / `parse()`.
  - `pub enum IncidentState { Queued, Running, Closed }` (snake_case).
  - `pub struct Incident { id: i64, host: String, triggers: Vec<String>, opened_at: u64, started_at: Option<u64>, closed_at: Option<u64>, state: IncidentState, outcome: Option<Outcome>, diagnosis: Option<String>, recommendation: Option<String>, recap: Option<String>, done_at: Option<u64> }` — `Serialize, Deserialize, Clone, PartialEq, Debug`.
  - `pub enum ActionMode { Auto, Chat }` (snake_case).
  - `pub struct Action { id: i64, incident: Option<i64>, at: u64, mode: ActionMode, tool: String, host: Option<String>, args: String, ok: bool, result: String }` — `result` is cut to 300 chars on write.
  - `impl Store`: `open_incident(&mut self, host: &str, trigger: &str, now: u64) -> rusqlite::Result<i64>`, `add_trigger(&mut self, id: i64, trigger: &str) -> rusqlite::Result<()>` (keeps at most 10 triggers, later ones counted as `"…and N more"`), `start_incident(&mut self, id: i64, now: u64)`, `close_incident(&mut self, id: i64, now: u64, outcome: Outcome, diagnosis: &str, recommendation: Option<&str>, recap: &str)`, `incident(&self, id: i64) -> rusqlite::Result<Option<Incident>>`, `incidents(&self, since: u64, limit: usize) -> rusqlite::Result<Vec<Incident>>` (newest first by `opened_at`), `waiting_on_owner(&self, since: u64) -> rusqlite::Result<Vec<Incident>>` (closed, outcome `needs_you` or `recommend`, `done_at` null, newest first), `mark_done(&mut self, id: i64, now: u64) -> rusqlite::Result<bool>`, `interrupt_open(&mut self, now: u64) -> rusqlite::Result<usize>`, `log_action(&mut self, a: &NewAction) -> rusqlite::Result<i64>`, `actions_for(&self, incident: i64) -> rusqlite::Result<Vec<Action>>`, `outcome_counts(&self, since: u64) -> rusqlite::Result<BTreeMap<String, u64>>`, `prune_caretaker(&mut self, now: u64, days: u64) -> rusqlite::Result<usize>`.
  - `pub struct NewAction<'a> { incident: Option<i64>, at: u64, mode: ActionMode, tool: &'a str, host: Option<&'a str>, args: &'a str, ok: bool, result: &'a str }`.
  - `pub fn recap_text(inc: &Incident, actions: &[Action]) -> String` (exact format in Step 3).

- [ ] **Step 1: Write failing tests** in `records.rs` (`Store::in_memory()`):
  - `incident_lifecycle`: open → add_trigger → start → close(`recommend`, "nginx keeps failing on a bad config", Some("run nginx -t and fix the config")) → `incident(id)` has state `closed`, both triggers, `closed_at`, and the outcome; `waiting_on_owner(0)` lists it; `mark_done` → it no longer does; `mark_done` on an unknown id → `false`.
  - `interrupted_incidents_are_closed`: one queued and one running incident; `interrupt_open(t) == 2`; both closed `needs_you` with diagnosis `not finished: walldeck restarted or its config changed`.
  - `actions_round_trip_and_cut`: a 1000-char result is stored as 300 chars ending in `…`; `actions_for` returns them oldest first; chat actions (`incident: None`) don't appear in any incident's list.
  - `prune_keeps_90_days`: incidents and their actions older than 90 days go; newer stay; chat actions older than 90 days go.
  - `outcome_counts_since`: counts by outcome string for closed incidents with `closed_at >= since`.
  - `recap_from_actions_only` — see Step 3's format; asserts the exact text for (a) two ok calls on `nas` and one refused call, with a recommendation, and (b) no actions at all.
- [ ] **Step 2: Run them; they fail.** `cargo test --locked -p walldeck-core caretaker::records`
- [ ] **Step 3: Implement.** Tables `incidents` (`id, host, triggers TEXT json, opened_at, started_at, closed_at, state, outcome, diagnosis, recommendation, recap, done_at`) and `actions` (`id, incident NULL, at, mode, tool, host, args, ok, result`) with indexes on `incidents(opened_at)` and `actions(incident)`, `actions(at)`. `recap_text` format, lines joined with `\n`, the last two only when present:

  ```
  {host}: {word} — {diagnosis}
  Seen: {triggers joined with "; "}
  Checked: {calls}
  Suggested: {recommendation}
  ```
  `{word}` is `suggestion` (recommend), `nothing to do` (no_action), `needs you` (needs_you). `{calls}` lists each distinct `tool on host` (or just `tool` with no host) in first-call order with `×N` after repeats, joined with `, `, then ` ({k} refused or failed)` when any action has `ok = false`; with no actions it is `nothing`.
- [ ] **Step 4: Hook pruning** into `maintenance.rs` next to the error prune (hourly): `prune_caretaker(now, KEEP_DAYS)`, logging like the error prune.
- [ ] **Step 5: Run tests; they pass.** `cargo test --locked`
- [ ] **Step 6: Commit** — `caretaker: incident and action records`

### Task 3: Log chat tool calls; bound the ask body

**Files:**
- Modify: `crates/walldeck-core/src/caretaker/toolbox.rs`, `crates/walldeck/src/server.rs`, `crates/walldeck/tests/api.rs`

**Interfaces:**
- Consumes: `records::{ActionMode, NewAction}`, `Store::log_action` (Task 2).
- Produces: `ToolOutcome` gains `pub ok: bool` (true only when a read tool returned data). `HubToolbox::logging(self, mode: ActionMode, incident: Option<i64>) -> HubToolbox` — every call through it writes one action (tool name as asked, host if known, the arguments string cut to 300 chars, `ok`, result text). Default (`HubToolbox::new`) does not log.

- [ ] **Step 1: Write failing tests**
  - `toolbox.rs` `logging_toolbox_writes_actions`: a `logging(ActionMode::Chat, None)` toolbox with the recording fake caller; one `logs` call on `pi` and one `restart_unit` call → two actions, the first `ok = true` host `pi`, the second `ok = false` with the refusal text.
  - `api.rs` `ask_body_over_256k_is_413`: a 300 KiB body with a valid token gets 413 and the fake model gets no request.
  - `api.rs` `ask_logs_tool_calls_as_chat`: after a chat in which the fake model calls `homelab_status` once, `hub.store().actions_since(...)`-style check (add `Store::chat_actions(since, limit)` in records.rs if needed) shows one `chat` action.
- [ ] **Step 2: Run them; they fail.**
- [ ] **Step 3: Implement.** Write the action with a short synchronous `hub.store()` lock after the call returns; never across an await. On the `/api/caretaker/ask` route add `DefaultBodyLimit::max(256 * 1024)` (route-level layer). The route uses `HubToolbox::new(hub).logging(ActionMode::Chat, None)`.
- [ ] **Step 4: Run tests; they pass.** `cargo test --locked`
- [ ] **Step 5: Commit** — `caretaker: log chat tool calls; cap the ask body at 256 KiB`

### Task 4: Triggers and the incident queue

**Files:**
- Create: `crates/walldeck-core/src/caretaker/triggers.rs`, `crates/walldeck-core/src/caretaker/queue.rs`

**Interfaces:**
- Produces (`triggers`):
  - `pub struct Trigger { pub host: String, pub text: String }`
  - `pub struct Watch { … }` with `pub fn baseline(s: &State) -> Watch` and `pub fn diff(&mut self, s: &State) -> Vec<Trigger>`.
- Produces (`queue`):
  - `pub const MERGE_SECS: u64 = 60; pub const MAX_OPEN: usize = 10;`
  - `pub struct Queue` with `pub fn new() -> Queue`, `pub fn push(&mut self, t: &Trigger, now: u64, store: &mut Store) -> rusqlite::Result<()>`, `pub fn next_ready(&mut self, now: u64) -> Option<(i64, String)>` (incident id, host; marks it running), `pub fn finish(&mut self, id: i64)`, `pub fn open_count(&self) -> usize`.

- [ ] **Step 1: Write failing tests**
  - `triggers.rs`:
    - `host_turning_warn_or_down_triggers`: ok→warn gives `nas is warn: disk / at 93%`; ok→down gives `nas is down: unreachable: no answer`; warn→down triggers; down→warn does **not** (recovering); unknown→ok and warn→ok do not; a reason of `None` reads `no reason given`.
    - `new_error_groups_trigger_at_error_or_worse`: a new active group (state `new`) at `error` gives `error on nas from nginx.service: <message>`; `critical` likewise; `warning` does not; the same id seen again does not; a group that left the active `new` set and came back (reopened) triggers again. Messages cut to 200 chars.
    - `baseline_does_not_trigger`: `Watch::baseline` of a state with a down host and an error group, then `diff` of the same state → no triggers.
  - `queue.rs` (with `Store::in_memory()`):
    - `triggers_within_60s_merge`: two triggers for `nas` 30 s apart → one incident with both triggers; `next_ready(first + 59)` is `None`, `next_ready(first + 60)` is that incident.
    - `flapping_host_makes_one_incident_while_open`: five triggers for `nas` over 10 minutes while its incident is queued or running → one incident with five triggers; after `finish`, a new trigger opens a second incident.
    - `too_many_open_incidents_skip_the_model`: 12 hosts trigger at once → 10 queued; the other 2 are closed at once as `needs_you` with diagnosis `not looked at: too many problems at once` and a recap built by `recap_text` (no actions).
    - `ready_is_oldest_first`.
- [ ] **Step 2: Run them; they fail.** `cargo test --locked -p walldeck-core caretaker::triggers caretaker::queue`
- [ ] **Step 3: Implement.** `Watch` keeps each host's last `Status` and the set of active group ids with state `new`. Pure: no clock, no I/O in `triggers.rs`.
- [ ] **Step 4: Run tests; they pass.**
- [ ] **Step 5: Commit** — `caretaker: triggers from walldeck's state, merged into incidents`

### Task 5: The investigation

**Files:**
- Create: `crates/walldeck-core/src/caretaker/investigate.rs`
- Modify: `crates/walldeck-core/src/caretaker/prompt.rs` (incident prompt), `crates/walldeck-core/src/caretaker/agent.rs` (make the budget helpers `pub(crate)`: `trim_history`, `cap_to` use, `PROMPT_CHAR_BUDGET`, `MIN_ROOM`)

**Interfaces:**
- Consumes: `Model`, `Message`, `Toolbox`, `schemas`, `toolbox::cap_to`, records (Task 2).
- Produces:
  - `pub const CONCLUDE: &str = "conclude";` and `pub fn conclude_schema() -> Value` — parameters `outcome` (enum `recommend`, `no_action`, `needs_you`, required), `diagnosis` (string, required), `recommendation` (string).
  - `pub struct Conclusion { pub outcome: Outcome, pub diagnosis: String, pub recommendation: Option<String> }`
  - `pub trait TurnGate: Sync { fn turn_permit(&self) -> impl Future<Output = Box<dyn Send>> + Send; }` — what investigate awaits before each model turn; the time spent waiting does not count against the deadline. Task 6 implements it over the Hub; tests use a no-op gate.
  - `pub async fn investigate(model: &impl Model, tools: &impl Toolbox, gate: &impl TurnGate, tool_schemas: &[Value], system: String, brief: String, max_steps: u32, max_minutes: u32) -> Conclusion`
  - In `prompt.rs`: `pub const INCIDENT_PROMPT: &str` (≤14 lines) and `pub fn incident_system(cfg: &Config, now_unix: u64) -> String` (the prompt plus the same hosts and UTC lines as `system_message`), `pub fn incident_brief(inc: &Incident, snap: &State, groups: &[Group]) -> String` (the triggers, the host's status, reason and metrics line if known, and up to 5 of the host's active groups as one line each).

- [ ] **Step 1: Write failing tests** (scripted `FakeModel`, `FakeTools` and a no-op gate, like `agent.rs`'s tests):
  - `concludes_with_recommendation`: model calls `logs`, then `conclude {"outcome":"recommend","diagnosis":"…","recommendation":"…"}` → that `Conclusion`; the tools saw exactly the `logs` call.
  - `no_conclusion_means_needs_you`: model answers plain text twice → `needs_you`, diagnosis `the caretaker did not reach a conclusion` (any text the model gave is not used).
  - `bad_conclude_gets_an_error_then_retries`: `conclude {"outcome":"fixed"}` → tool result `conclude needs outcome (recommend, no_action or needs_you) and a diagnosis; recommend also needs a recommendation`; then a valid conclude is accepted.
  - `steps_run_out_then_only_conclude_is_offered`: with `max_steps = 2`, after two tool calls the next turn's `tools` list is exactly `[conclude_schema()]` and the last message is the user note `You have used all your tool calls. Call conclude now with what you found.`
  - `diagnosis_and_recommendation_are_cut_to_300_chars`.
  - `deadline_excludes_gate_wait`: a gate that waits 300 ms before each of 3 turns, with a deadline of 500 ms of model time and a model that answers instantly → the investigation still concludes normally.
  - `incident_prompt_mentions_conclude_and_no_changes`: `INCIDENT_PROMPT` contains `conclude`, `cannot change anything`, and is ≤14 lines.
  - `brief_lists_triggers_status_and_groups` with exact text for one host in warn with one group.
- [ ] **Step 2: Run them; they fail.** `cargo test --locked -p walldeck-core caretaker::investigate caretaker::prompt`
- [ ] **Step 3: Implement.** Same message rules as chat (tool results answer every call; synthesized ids; budgets from `agent.rs`), but no event stream: text from the model is ignored except as the assistant message. The tools offered are `schemas(cfg)` plus `conclude_schema()`; a `conclude` call is handled inside `investigate`, never sent to the toolbox. `conclude` with a valid outcome ends the loop at once, even when other calls came in the same turn (those get `skipped: the investigation is concluded`). Any `ModelError` → `needs_you` with diagnosis `the model failed: {error}`.
- [ ] **Step 4: Run tests; they pass.**
- [ ] **Step 5: Commit** — `caretaker: investigate one incident and conclude`

### Task 6: The runner, the wall's view and the daily summary

**Files:**
- Create: `crates/walldeck-core/src/caretaker/runner.rs`
- Modify: `crates/walldeck-core/src/hub.rs`, `crates/walldeck-core/src/state.rs`, `crates/walldeck-core/src/collect/mod.rs`, `crates/walldeck-core/src/config.rs` + `walldeck.example.toml`, `crates/walldeck/src/server.rs` (the ask route registers as foreground)

**Interfaces:**
- Consumes: Tasks 2, 4, 5.
- Produces:
  - `Hub::foreground(&self) -> Foreground` (RAII; counts a chat waiting for the model) and `Hub::background_permit(&self) -> impl Future<Output = OwnedSemaphorePermit>` (waits until no chat is waiting and the gate is free; polls every 500 ms). `HubGate(Arc<Hub>)` implements `TurnGate` with it.
  - `state::CaretakerView { enabled: bool, model_ok: Option<bool>, investigating: Option<String>, waiting: Vec<IncidentLine>, recent: Vec<IncidentLine>, quiet_24h: u64, daily: Option<String> }` and `IncidentLine { id: i64, host: String, outcome: String, at: u64, line: String }` (`line` = the recap's first line, cut to 160 chars). `State.caretaker: CaretakerView`.
  - `Hub::refresh_caretaker(&self)` — rebuilds the view from the store: `waiting` = `waiting_on_owner(now − 7 days)` up to 5; `recent` = last 5 closed incidents within 7 days with outcome `recommend` or `needs_you` that are not in `waiting`; `quiet_24h` = `no_action` count in 24 h; `daily` from meta `caretaker_daily`.
  - `pub async fn follow_caretaker(hub: Arc<Hub>)`, started from `collect::start` when `cfg.caretaker.enabled`.
  - Config: `[caretaker] daily_recap = "08:00"` (local time, `HH:MM`); `problems()` line `[caretaker] daily_recap must be HH:MM (24-hour), like "08:00"`.
  - `pub fn daily_text(counts: &BTreeMap<String, u64>, waiting: usize) -> String`.

- [ ] **Step 1: Write failing tests**
  - `hub.rs` `chat_gets_the_model_between_incident_turns`: a background task loops `background_permit()` → hold 200 ms → drop; a `foreground()` + `model_gate().acquire_owned()` started meanwhile gets the permit within 400 ms, and the background task doesn't get it again until the foreground guard drops.
  - `runner.rs` `runner_investigates_a_new_problem` (paused tokio time, `FakeModel`/`FakeTools` injected through a `Runner::with(model, tools)` test seam): settle 120 s; a host turns warn; after 60 s the incident runs; it closes as `recommend`; `hub.snapshot().caretaker.waiting[0].line` starts with `nas: suggestion — `; the actions are logged as `auto` with the incident id.
  - `runner.rs` `nothing_triggers_while_settling`: a host goes down at 30 s after start → no incident.
  - `runner.rs` `host_down_skips_the_model`: an incident for a host whose status is `down` when its turn comes closes as `needs_you` with diagnosis `{host} is unreachable; nothing to look at until it answers` and the model gets no request.
  - `runner.rs` `restart_closes_unfinished`: `follow_caretaker` start calls `interrupt_open` (one running incident in the store → closed).
  - `runner.rs` `daily_text_format`: `{"needs_you":1,"recommend":2,"no_action":5}`, 1 waiting → `Last 24 h: 8 looked at: 1 needs you, 2 suggestions, 5 nothing to do. 1 still waiting on you.`; all zero → `Last 24 h: nothing came up.`
  - `runner.rs` `model_health_sets_model_ok`: a fake `/health` answering 200 then nothing → `model_ok` `Some(true)` then `Some(false)`.
  - `config.rs`: `daily_recap` default `"08:00"`; `"8:00"`, `"24:00"`, `"08:60"` give the problems line; round trip.
- [ ] **Step 2: Run them; they fail.**
- [ ] **Step 3: Implement the runner loop:** every 2 s (and on `hub.subscribe()` changes): before `SETTLE_SECS = 120` only refresh the baseline; afterwards `diff` → `queue.push`; if nothing is running and `next_ready` gives one, spawn the investigation (kept in an abort-on-drop handle so a config reload stops it) with `HubToolbox::new(hub).logging(ActionMode::Auto, Some(id))`, `HubGate`, `max_steps`/`max_minutes` from config; on finish write `close_incident` with `recap_text(&inc, &actions_for(id))`, `queue.finish`, `refresh_caretaker`. Every 60 s while idle, GET `{model_url}/health` (3 s timeout) → `model_ok`. Once a day at `daily_recap` local time (`libc::localtime_r`; no date crate), write meta `caretaker_daily` = `daily_text(...)` and refresh. The ask route holds `hub.foreground()` while it waits for the gate.
- [ ] **Step 4: Run tests; they pass.** `cargo test --locked`
- [ ] **Step 5: Commit** — `caretaker: run incidents in the background; the wall's view; daily summary`

### Task 7: Records over the API and the CLI

**Files:**
- Modify: `crates/walldeck/src/server.rs`, `crates/walldeck/src/client.rs`, `crates/walldeck/src/main.rs`, `crates/walldeck/tests/api.rs`

**Interfaces:**
- Produces:
  - `GET /api/caretaker/incidents?days=7&limit=50` → `[Incident]` (no token, like `/api/errors`; `days` 1..=90, `limit` ≤500).
  - `GET /api/caretaker/incidents/{id}` → `{"incident": Incident, "actions": [Action]}`, 404 `no such incident`.
  - `POST /api/caretaker/incidents/{id}/done` (token) → 204; 404 `no such incident`. Refreshes the view.
  - `GET /api/caretaker/summary` → `{"text": daily_text(last 24 h), "waiting": [IncidentLine]}`.
  - CLI: `walldeck incidents [--days N]` (table: id, when, host, outcome, first recap line), `walldeck recap [ID] [--day]` (no args: the recaps of the last 5 closed incidents, blank line between; `ID`: that incident's recap and its actions, one line each `HH:MM tool on host: ok|refused` ; `--day`: the summary text then the waiting lines), `walldeck incident-done ID`.

- [ ] **Step 1: Write failing tests** in `api.rs`: `incidents_list_and_detail`, `incident_done_needs_token` (401 without, 204 with, then absent from `/api/caretaker/summary`'s `waiting`), `incident_unknown_is_404`, `summary_counts_last_day`; in `client.rs` a unit test `recap_lines_format` for the `ID` view's action lines.
- [ ] **Step 2: Run them; they fail.**
- [ ] **Step 3: Implement**, following `errors` / `error_action` and `Client::groups` / `action`.
- [ ] **Step 4: Run tests; they pass.**
- [ ] **Step 5: Commit** — `caretaker: incidents and recaps over the API and the CLI`

### Task 8: The caretaker panel and settings

**Files:**
- Modify: `crates/walldeck/web/logic.js`, `logic.test.js`, `app.js`, `style.css`, `settings.js`, `settings.html`; `crates/walldeck-core/src/config.rs` (`PANELS` gains `"caretaker"`; the default panel list does **not**)

**Interfaces:**
- Consumes: `state.caretaker` (Task 6).
- Produces: `WD.caretakerModel(state, now) -> { show: bool, offline: bool, waiting: [{id, host, line, when, outcome}], recent: [...], quiet: string, daily: string|null, investigating: string|null }`; `layout()` places `caretaker` in the right-hand column under `errors` (and, in the three-column layout, under `errors` in the middle column).

- [ ] **Step 1: Write failing node tests**
  - `caretakerModel hides when disabled`: `enabled: false` → `show: false`.
  - `caretakerModel lists waiting first and counts quiet ones`: `quiet_24h: 5` → `quiet: "5 routine checks, nothing to do"`; `0` → `""`; `when` uses `fmtAgo`.
  - `caretakerModel says model offline`: `model_ok: false` → `offline: true`.
  - `layout with caretaker`: `["servers","errors","caretaker"]` → areas `"servers errors" "servers caretaker"`; `["servers","errors","caretaker","sports","github","news"]` → three columns with areas `"servers errors sports" "servers caretaker sports" "servers github news"`; `["servers","caretaker"]` → `"servers caretaker"`. Existing layout tests unchanged.
- [ ] **Step 2: Run them; they fail.** `node --test crates/walldeck/web/*.test.js`
- [ ] **Step 3: Implement.** Panel title `Caretaker`; aside shows `looking at {host}…` while investigating, `model offline` (warn style) when offline. Rows: waiting items (warn style, `needs you` or `suggestion` tag), then recent, then the quiet line and the daily line in the footer. Empty: `Nothing needs you`. All text via `textContent`. Settings: a "Caretaker" card with the `enabled` checkbox and the `daily_recap` field (validated like other fields; message as in config), saved through the existing config save; the panel appears in the panels list because the server's `PANELS` includes it.
- [ ] **Step 4: Run tests; they pass.** Node tests, `cargo test --locked`, and a look with `cargo run -p walldeck -- serve --demo --web-dir crates/walldeck/web --listen 127.0.0.1:18080` after Task 9 (note it in the report if Task 9 isn't in yet).
- [ ] **Step 5: Commit** — `wall: the caretaker panel; caretaker settings`

### Task 9: Demo mode runs the whole loop; README

**Files:**
- Create: `crates/walldeck-core/src/caretaker/scripted.rs`
- Modify: `crates/walldeck-core/src/demo.rs`, `crates/walldeck-core/src/caretaker/toolbox.rs` (a demo `OutpostCaller`), `crates/walldeck/src/server.rs` and `runner.rs` (pick the model through one function), `README.md`

**Interfaces:**
- Produces: `pub enum AnyModel { Llama(LlamaModel), Scripted(ScriptedModel) }` implementing `Model`; `pub fn model_for(hub: &Hub) -> AnyModel` (scripted when `hub.snapshot().demo`); `HubToolbox::for_hub(hub)` uses a `DemoCaller` in demo mode that answers `overview`, `unit_status`, `logs` with canned data shaped like the real outpost's.
- `ScriptedModel`: with `conclude` among the tools: turn 1 calls `homelab_status`; turn 2 calls `overview` on the brief's host when it has an outpost, else skips to turn 3; turn 3 calls `conclude` `recommend` with diagnosis `Demo: {first trigger}` and recommendation `This is demo mode; nothing was checked on a real machine.` Without `conclude` (chat): turn 1 calls `homelab_status`; turn 2 streams `Demo mode: walldeck sees {n} hosts, {k} not ok. Ask the real model on the Pi for more.` in three chunks.

- [ ] **Step 1: Write failing tests**
  - `scripted.rs` `scripted_incident_concludes` and `scripted_chat_answers` (through `investigate` and `run_chat`).
  - `demo.rs` `demo_produces_an_incident` (paused time): a demo hub with `follow_caretaker` running and the demo scenario ticking produces at least one closed incident within the scenario's first warn period plus `SETTLE_SECS + MERGE_SECS`, and `snapshot().caretaker.waiting` is non-empty.
  - `api.rs` `demo_ask_streams_scripted_answer`.
- [ ] **Step 2: Run them; they fail.**
- [ ] **Step 3: Implement.** The demo config turns `[caretaker] enabled = true`, marks one demo host `outpost = true`, and adds `caretaker` to the demo's panels.
- [ ] **Step 4: README**: a section "Caretaker incidents" after "Caretaker model": what triggers an incident, the 60 s merge, one at a time, recommend-only in this version, what the panel shows, `walldeck incidents`, `walldeck recap [ID] [--day]`, `walldeck incident-done ID`, `daily_recap`, records kept 90 days, and that `serve --demo` shows it all with a scripted model.
- [ ] **Step 5: Run everything.** `cargo test --locked`, node tests, clippy, fmt; start the demo server as in Task 8 and `curl -s 127.0.0.1:18080/api/caretaker/summary` after ~3 minutes shows a waiting item; stop it.
- [ ] **Step 6: Commit** — `caretaker: demo mode runs incidents and chat with a scripted model; README`
