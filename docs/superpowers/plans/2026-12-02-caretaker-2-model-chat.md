# Caretaker, part 2: the model service and read-only chat — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The owner can ask the Pi's local model questions about the homelab, from `walldeck ask "…"` or a chat box on the settings page. The model answers by looking at walldeck's state and calling the outposts' read-only tools. It changes nothing.

**Architecture:**
- A new `walldeck_core::caretaker` module:
  - a streaming client for llama-server's OpenAI-compatible chat API;
  - a toolbox that turns model tool calls into walldeck state lookups and outpost read requests;
  - an agent loop with step and time limits.
- `walldeck serve` exposes it as `POST /api/caretaker/ask`, streamed over Server-Sent Events. The route needs the token, and only one model conversation runs at a time.
- The model itself runs as a separate systemd service (`walldeck-model.service`).

**Tech Stack:** Rust (edition 2024, 1.88), tokio, reqwest (streaming), axum SSE, plain JS with `node --test`, systemd, llama.cpp `llama-server`, Qwen3.5-2B GGUF.

**Spec:** `docs/superpowers/specs/2026-12-02-caretaker-design.md`, sections 1, 5 and 6; this is rollout step 2. Part 1 (outposts) is merged. Part 3 adds incidents, records, recaps and fixes; part 4 is `install.sh --caretaker`.

## Global Constraints

- Rust 1.88, edition 2024. These must pass:
  - `cargo fmt --check`
  - `cargo clippy --locked --all-targets -- -D warnings`
  - `cargo test --locked`
  - `node --test crates/walldeck/web/*.test.js`
  - `sh -n` on every shell script
- Every new `.rs` file starts with `// SPDX-License-Identifier: GPL-3.0-or-later`. Config structs use `#[serde(deny_unknown_fields)]`, and the mistakes serde can't catch go in `Config::problems()`.
- **Read-only in this part.** The model gets no fix tools. `restart_unit`, `vacuum_journal`, `clean_package_cache` and `start_job` must never be offered to the model or reachable from the toolbox; the toolbox refuses them by name.
- `[caretaker]` defaults:
  - `enabled = false`
  - `model_url = "http://127.0.0.1:8081"`
  - `max_steps = 8` (allowed 1..=20)
  - `max_minutes = 5` (allowed 1..=30)
  - Existing `outpost_key` is unchanged.
- The model service:
  - is `llama-server`, listening on `127.0.0.1:8081` only, with context `8192` tokens;
  - runs tool calling via `--jinja`;
  - turns thinking off per request with `"chat_template_kwargs": {"enable_thinking": false}`.
  - *verify* both the flag and the request field against the llama.cpp version installed.
- Service limits: `MemoryMax=3G`, `Nice=10`, `CPUWeight=20`, threads `3`. The kiosk and walldeck's checks must win under load.
- Model request timeouts:
  - connect: 3 s, after which the error is "model offline";
  - one turn: whatever remains of the conversation's `max_minutes` deadline.
- Each tool result sent to the model is capped at `4000` characters, ending in `…(cut)` when cut.
- Chat input limits:
  - at most `12` messages;
  - each message at most `4000` characters;
  - roles `user` and `assistant` only;
  - the last message must be `user`.
- One conversation with the model at a time, shared through `Hub::model_gate()`. A request waits at most `60` s for its turn, then gets `503` "the caretaker is busy, try again in a minute".
- The chat route requires the token, using `authorize()` like every other write. With `enabled = false` it answers `409` "the caretaker is off ([caretaker] enabled = false)".
- SSE event names and data:
  - `tool` `{"tool": "<name>", "host": "<host or null>"}`
  - `text` `{"delta": "<text>"}`
  - `done` `{}`
  - `error` `{"message": "<one plain sentence>"}`

## Review Focus

1. **The model service isn't running** (not installed yet, crashed, or still loading). The owner should see "the model is offline" within a few seconds, and the wall must be unaffected.
   - Task 1: `connection_refused_is_offline`
   - Task 4: `ask_when_model_offline_streams_error`
2. **The 2B model asks for something wrong:** a host that doesn't exist or has no outpost, a tool that doesn't exist, a fix tool, or arguments that aren't JSON. The model should get a short error back and carry on, without a crash or a dead stream.
   - Task 2: `bad_calls_become_error_text`
3. **The model keeps calling tools and never answers.** After `max_steps` tool calls it must answer with what it has, and at the deadline the user gets an error rather than a hang.
   - Task 3: `step_limit_forces_an_answer`
   - Task 3: `deadline_ends_with_error`
4. **Two chats at once** (a second tab, or the CLI while the page is open). The second waits its turn, then gets "busy", and never runs alongside the first.
   - Task 4: `second_ask_waits_then_busy`
5. **The user closes the page mid-answer.** The model request is dropped so the Pi's CPU is freed, and the gate is released.
   - Task 4: `client_disconnect_releases_gate`

---

## File Structure

- Create `crates/walldeck-core/src/caretaker/mod.rs`: module docs and `pub mod` lines.
- Create `crates/walldeck-core/src/caretaker/model.rs`: chat message types, the `Model` trait, and `LlamaModel` (streaming HTTP client).
- Create `crates/walldeck-core/src/caretaker/toolbox.rs`: tool schemas, the `Toolbox` trait, and `HubToolbox` (walldeck state plus outpost reads).
- Create `crates/walldeck-core/src/caretaker/agent.rs`: `ChatEvent`, `Limits`, and `run_chat`.
- Create `crates/walldeck-core/src/caretaker/prompt.rs`: the system prompt and `system_message`.
- Modify `crates/walldeck-core/src/config.rs`: the new `Caretaker` fields and their problems.
- Modify `crates/walldeck-core/src/hub.rs`: `model_gate`.
- Modify `crates/walldeck-core/Cargo.toml`: add the reqwest `stream` feature and `futures-util`.
- Modify `crates/walldeck/src/server.rs`: the route `POST /api/caretaker/ask`, plus `chat.js` and `chat-model.js` in `EMBEDDED`.
- Modify `crates/walldeck/src/client.rs` and `main.rs`: `walldeck ask`.
- Create `crates/walldeck/web/chat-model.js` and `chat-model.test.js`: SSE parsing and history trimming.
- Create `crates/walldeck/web/chat.js`: the chat box wiring. Modify `settings.html`.
- Create `deploy/walldeck-model.service`. Modify `walldeck.example.toml` and `README.md`.

---

### Task 1: Streaming model client

**Files:**
- Create: `crates/walldeck-core/src/caretaker/mod.rs`, `crates/walldeck-core/src/caretaker/model.rs`
- Modify: `crates/walldeck-core/src/lib.rs`, `crates/walldeck-core/Cargo.toml`

**Interfaces:**
- Produces:
  - `pub enum Role { System, User, Assistant, Tool }` (serde, lowercase).
  - `pub struct ToolCall { pub id: String, pub name: String, pub arguments: String }`.
  - `pub struct Message { pub role: Role, pub content: String, pub tool_calls: Vec<ToolCall>, pub tool_call_id: Option<String> }`, with constructors `Message::system(s)`, `user(s)`, `assistant(s)` and `tool_result(id, s)`. `to_api(&self) -> serde_json::Value` produces the OpenAI chat message shape: `tool_calls` as `[{id, type:"function", function:{name, arguments}}]` and omitted when empty; `tool_call_id` only on tool messages.
  - `pub struct Turn { pub content: String, pub tool_calls: Vec<ToolCall> }`.
  - `pub enum ModelError { Offline(String), Http { status: u16, body: String }, Bad(String), Timeout }`. Its `Display` is one plain sentence each; `Offline` begins "the model is offline".
  - `pub trait Model: Sync { fn turn(&self, messages: &[Message], tools: &[serde_json::Value], deadline: tokio::time::Instant, on_text: &mut (dyn FnMut(&str) + Send)) -> impl Future<Output = Result<Turn, ModelError>> + Send; }`
  - `pub struct LlamaModel { url: String, http: reqwest::Client }`, `LlamaModel::new(url: &str) -> LlamaModel` (connect timeout 3 s, no overall timeout). It implements `Model` by POSTing `{url}/v1/chat/completions` with `{"messages", "tools" (omitted when empty), "stream": true, "temperature": 0.2, "chat_template_kwargs": {"enable_thinking": false}}`, then parsing the SSE body.
  - `pub fn parse_stream_chunk(acc: &mut TurnBuilder, data: &str) -> Result<bool, ModelError>`: applies one `data:` payload and returns `true` on `[DONE]`. `TurnBuilder` accumulates content deltas and `tool_calls` deltas keyed by `index` (concatenating `function.arguments` pieces; `id` and `name` come from the first delta that has them), and returns each content delta so the caller can pass it to `on_text`. It's `pub` for tests.
  - Connection refused, or failing to connect within 3 s, gives `Offline`. A non-2xx answer gives `Http`, with the body cut to 300 chars. Reaching the deadline gives `Timeout`. A malformed chunk gives `Bad`.
- `Cargo.toml`: reqwest gets the `stream` feature, and `futures-util = "0.3.34"` is added (the same version as the walldeck crate's). Keep `Cargo.lock` in sync.

- [ ] **Step 1: Write the failing tests** in `model.rs`:
  - `builder_joins_content_and_tool_call_pieces`: feed three chunks, as below. The finished `Turn` has content `"Hello"` and one tool call `{id:"c1", name:"overview", arguments:"{\"host\":\"rhel\"}"}`, and the content deltas seen are `["Hel","lo"]`.
    - `{"choices":[{"delta":{"content":"Hel"}}]}`
    - `{"choices":[{"delta":{"content":"lo","tool_calls":[{"index":0,"id":"c1","function":{"name":"overview","arguments":"{\"ho"}}]}}]}`
    - `{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"st\":\"rhel\"}"}}]}}]}`
  - `done_marker_ends`: `parse_stream_chunk(&mut b, "[DONE]")` returns `Ok(true)`.
  - `malformed_chunk_is_bad`: `"{nope"` gives `Err(ModelError::Bad(_))`.
  - `message_to_api_shapes`: an assistant message with one tool call serializes `tool_calls[0].type == "function"`; a user message has no `tool_calls` key; `tool_result("c1","x")` has `role "tool"` and `tool_call_id "c1"`.
  - `connection_refused_is_offline` (tokio): `LlamaModel::new("http://127.0.0.1:9")`, then `turn(...)`, gives `Err(ModelError::Offline(_))` within 4 s, and its `to_string()` starts with "the model is offline".
  - `streams_from_a_fake_server` (tokio): an axum or raw TCP server on `127.0.0.1:0` answers `text/event-stream` with two content chunks and `[DONE]`. `turn` returns the joined content, `on_text` got both deltas, and the request body the fake server saw has `"stream":true` and `chat_template_kwargs.enable_thinking == false`. If axum isn't available to core tests, write the HTTP response by hand on a `tokio::net::TcpListener`.
  - `deadline_is_timeout`: the fake server sends one chunk and then stalls. With a deadline 300 ms out, the result is `Err(ModelError::Timeout)`.
- [ ] **Step 2: Run them and confirm they fail**: `cargo test -p walldeck-core caretaker::model` fails to compile.
- [ ] **Step 3: Implement** `model.rs`, and `mod.rs` with `pub mod model;`. Add `pub mod caretaker;` to `lib.rs`. Read the body with `bytes_stream()`, split on `\n`, and handle lines starting with `data:`. Wrap the whole read in `tokio::time::timeout_at(deadline, …)`.
- [ ] **Step 4: Run** `cargo test -p walldeck-core caretaker::model` and confirm all pass. Then run clippy.
- [ ] **Step 5: Commit** with the message `caretaker: streaming client for the local model`.

---

### Task 2: The toolbox: walldeck state and outpost reads

**Files:**
- Create: `crates/walldeck-core/src/caretaker/toolbox.rs`

**Interfaces:**
- Consumes:
  - `crate::outpost::protocol::{parse_request, Request}` and `crate::outpost::client::call(host: &Host, cfg: &Config, req: &Request) -> Result<Response, RunError>`;
  - `Hub::snapshot().hosts` (`HostState { name, status, reason, .. }`) and `Hub::groups(all: bool, limit: usize) -> Vec<Group>` (`Group { host, source, level, message, count, last_seen, .. }`);
  - `Hub::config() -> Arc<Config>`.
- Produces:
  - `pub const TOOL_RESULT_CHARS: usize = 4000;` and `pub fn cap(s: String) -> String`. `cap` keeps at most 4000 chars, cuts on a char boundary, and appends `…(cut)` when it cuts.
  - `pub const READ_TOOLS: [&str; 6] = ["overview","unit_status","logs","top_processes","disk_usage","cleanup_estimate"];`
  - `pub fn schemas(cfg: &Config) -> Vec<serde_json::Value>`: OpenAI function-tool schemas for `homelab_status` (no parameters) and each of `READ_TOOLS`. Each outpost tool has a required `host` string whose `enum` lists the config's hosts with `outpost = true`. Further parameters:
    - `unit_status` and `logs`: `unit`;
    - `logs`: `priority` (enum `err`, `warning`, `notice`, `info`) and `since_minutes` (integer 1–1440);
    - `disk_usage`: `mount`.
    - Each tool has a description of at most one sentence.
    - With no outpost hosts, only `homelab_status` is returned.
  - `pub trait Toolbox: Sync { fn call(&self, name: &str, arguments: &str) -> impl Future<Output = ToolOutcome> + Send; }`
  - `pub struct ToolOutcome { pub host: Option<String>, pub text: String }`. `text` is already capped and is what goes back to the model.
  - `pub struct HubToolbox { hub: Arc<Hub> }`, `HubToolbox::new(hub)`. For `homelab_status` it returns compact JSON:
    - `hosts`: each host's name, status, and reason if there is one;
    - `errors`: the 20 newest active groups, each with host, source, level, message cut to 200 chars, count and last_seen.
  - For an outpost tool, `HubToolbox`:
    1. parses `arguments` as a JSON object;
    2. takes out `host`;
    3. checks that the host exists with `outpost = true`;
    4. builds `{"tool": name, "args": rest}`, omitting `args` when `rest` is empty;
    5. runs it through `parse_request`;
    6. refuses if `req.is_fix()`, as a second guard;
    7. calls `client::call`;
    8. renders the answer:
       - `ok` gives `data` as compact JSON;
       - refused gives `refused: <Refusal display>`;
       - error gives `error: <msg>`;
       - a `RunError` gives `could not reach <host>: <RunError display>`.
  - Error texts (exact, since the model reads them):
    - `unknown tool "<name>"; use one of: <comma list>`
    - `"<name>" changes things and is not available yet`, for any of the four fix names
    - `arguments must be a JSON object`
    - `no host named "<h>" with an outpost; hosts: <comma list>`
    - `bad arguments: <Refusal display>`
- The toolbox gets an injectable outpost caller so tests don't need ssh: `HubToolbox::with_caller(hub, caller: Arc<dyn OutpostCaller>)`. It uses `pub trait OutpostCaller: Send + Sync { fn call<'a>(&'a self, host: &'a Host, cfg: &'a Config, req: &'a Request) -> Pin<Box<dyn Future<Output = Result<Response, RunError>> + Send + 'a>>; }`, and the default caller wraps `client::call`.

- [ ] **Step 1: Write the failing tests** in `toolbox.rs`, using `Hub::new(cfg, true)` with two hosts (`rhel` with `outpost = true`, `pi` without) and a fake `OutpostCaller` that records requests and returns `Response::data(json!({"ok":1}))`:
  - `schemas_offer_only_read_tools_and_outpost_hosts`: the tool names are exactly `homelab_status` plus `READ_TOOLS`. No schema name contains `restart`, `vacuum`, `clean_package` or `start_job`. `overview`'s `host.enum == ["rhel"]`.
  - `homelab_status_lists_hosts_and_errors`: after `hub.record_error(...)` for one err-level event on `rhel`, the text parses as JSON with 2 hosts and 1 error, and the error's message is at most 200 chars.
  - `outpost_read_goes_through_parse_request`: `call("logs", r#"{"host":"rhel","unit":"nginx","since_minutes":30}"#)`. The fake saw `Request::Logs { unit: Some("nginx.service"), since_minutes: Some(30), priority: None }`, and the outcome's host is `Some("rhel")`.
  - `bad_calls_become_error_text`, one assertion per exact error text above:
    - `"reboot"` → unknown tool;
    - `"restart_unit"` → not available yet, and the fake is never called;
    - `"overview"` with arguments `"not json"` → arguments must be an object;
    - `"overview"` with `{"host":"pi"}` → no host named "pi";
    - `"unit_status"` with `{"host":"rhel","unit":"-x"}` → begins `bad arguments:`.
  - `unreachable_host_is_text`: the fake returns `Err(RunError::NoResponse("timed out".into()))`, and the text begins `could not reach rhel:`.
  - `cap_cuts_on_char_boundary`: a 5000-char string of `é` comes back as exactly 4000 chars of `é` plus `…(cut)`, and a short string is unchanged.
- [ ] **Step 2: Run them and confirm they fail**: `cargo test -p walldeck-core caretaker::toolbox` fails to compile.
- [ ] **Step 3: Implement** `toolbox.rs` and add `pub mod toolbox;`.
- [ ] **Step 4: Run** `cargo test -p walldeck-core caretaker::toolbox` and confirm all pass. Then run clippy.
- [ ] **Step 5: Commit** with the message `caretaker: read-only toolbox over walldeck state and outposts`.

---

### Task 3: The agent loop, the prompt, and `[caretaker]` settings

**Files:**
- Create: `crates/walldeck-core/src/caretaker/agent.rs`, `crates/walldeck-core/src/caretaker/prompt.rs`
- Modify: `crates/walldeck-core/src/config.rs`, `walldeck.example.toml`

**Interfaces:**
- Consumes: `Model`, `Message`, `Turn`, `ModelError` (Task 1); `Toolbox`, `ToolOutcome`, `schemas` (Task 2).
- Produces:
  - Config: `Caretaker` gains `enabled: bool` (false), `model_url: String` ("http://127.0.0.1:8081"), `max_steps: u32` (8) and `max_minutes: u32` (5), all `serde(default)`. `problems()` adds:
    - `caretaker.max_steps must be between 1 and 20`
    - `caretaker.max_minutes must be between 1 and 30`
    - `caretaker.model_url must start with http:// or https://`
  - `pub struct Limits { pub max_steps: u32, pub deadline: tokio::time::Instant }` and `Limits::from_config(c: &Caretaker) -> Limits`, with the deadline set to now + `max_minutes`.
  - `pub enum ChatEvent { Tool { tool: String, host: Option<String> }, Text(String), Done, Error(String) }`.
  - `pub async fn run_chat(model: &impl Model, tools: &impl Toolbox, tool_schemas: &[Value], system: String, history: Vec<Message>, limits: Limits, events: &tokio::sync::mpsc::Sender<ChatEvent>)`. It never returns an error; every outcome is an event. The loop:
    1. Start the messages with the system message, then the history.
    2. Call `model.turn(messages, tools, deadline, on_text)`, where `on_text` sends `ChatEvent::Text`.
    3. If the turn has no tool calls, send `Done` and return.
    4. Otherwise, push the assistant message with its tool calls. For each call, run it, send `Tool { tool, host: outcome.host }`, then push `tool_result(id, outcome.text)`.
    5. Count steps across all calls. Once `max_steps` is reached, make one last turn with no tools, after appending the system note `"You have used all your tool calls. Answer now with what you found, and say what you could not check."`.
    6. If the model still returns tool calls on that last turn, use its content if there is any. Either way, send `Done`.
    7. Any `ModelError` sends `Error(e.to_string())` and returns.
    8. If sending fails because the receiver is gone, return at once (the client left).
    9. Race every `model.turn(..)` and every tool call against `events.closed()` with `tokio::select!`, so a client that leaves mid-turn drops the in-flight model request at once.
  - `pub const SYSTEM_PROMPT: &str` and `pub fn system_message(cfg: &Config, now_unix: u64) -> String`. The result is `SYSTEM_PROMPT`, then a line `Machines you can look at: a, b` (or `none have an outpost yet; you can only use homelab_status`), then a line `Current time (UTC): <YYYY-MM-DD HH:MM>`.
  - The prompt text: you are the homelab's caretaker; you look, you do not change anything yet; check `homelab_status` first; use the fewest tool calls; say plainly what you checked and what you found; if unsure, say so; never invent output; answer in a few short sentences or a short list. At most 12 lines; the reviewer judges the wording.
- `walldeck.example.toml`: a commented `[caretaker]` block with the four new keys, their defaults, and a line pointing to the README's "Caretaker model" section.

- [ ] **Step 1: Write the failing tests** in `agent.rs`, with a `FakeModel` that pops scripted `Turn`s (or errors), records the `messages` and `tools` it was given, and sends a configurable list of text pieces to `on_text`, and a `FakeTools` that echoes `ToolOutcome { host: Some("rhel"), text: format!("{name} ok") }`:
  - `answer_without_tools`: one scripted turn with content "All fine" (sent as two pieces). The events are `[Text, Text, Done]`, and the first message the model saw is the system message.
  - `tool_then_answer`: turn 1 is a tool call `overview` with id `c1`, and turn 2 is content. The events are `[Tool{overview, Some(rhel)}, Text…, Done]`, and turn 2's messages end with an assistant message with one tool call, followed by `tool_result("c1","overview ok")`.
  - `step_limit_forces_an_answer`: with `max_steps = 2`, the model always asks for a tool, except that on a call with no tools it gives content "best effort". Exactly 2 `Tool` events are sent. The last model call had `tools` empty and its messages included the exact final system note. Events end with `Done`.
  - `deadline_ends_with_error`: `FakeModel` returns `Err(ModelError::Timeout)`, so the last event is `Error(m)` with `m` non-empty.
  - `stops_when_receiver_dropped`: drop the receiver before running; `run_chat` returns within 1 s and the model is called at most once.
  - `receiver_dropped_mid_turn_cancels_model`: `FakeModel::turn` sleeps 30 s and holds a guard that sets a flag when dropped. Drop the receiver after 100 ms; `run_chat` returns within 1 s and the flag is set (the model future was dropped).
  - In `prompt.rs`, `system_message_lists_outpost_hosts`: hosts `rhel` (outpost) and `pi` (none) give `Machines you can look at: rhel`; with none, the "none have an outpost yet" line appears; `now = 0` gives `1970-01-01 00:00`.
  - In `config.rs`, `caretaker_defaults_and_problems`: an empty config gives the four defaults; `max_steps = 0`, `max_minutes = 31` and `model_url = "ftp://x"` each produce their exact problem line; the example config has no problems.
- [ ] **Step 2: Run them and confirm they fail**: `cargo test -p walldeck-core caretaker::` fails to compile.
- [ ] **Step 3: Implement** `agent.rs`, `prompt.rs` and the config fields. For the time format, use plain arithmetic on unix seconds or an existing helper in the crate (check `state.rs`/`metrics.rs`); do not add a date crate.
- [ ] **Step 4: Run** `cargo test --locked` and confirm all pass. Then run clippy, and `cargo run -p walldeck -- check-config --config walldeck.example.toml`, which must report OK.
- [ ] **Step 5: Commit** with the message `caretaker: agent loop with step and time limits`.

---

### Task 4: `POST /api/caretaker/ask` and `walldeck ask`

**Files:**
- Modify: `crates/walldeck-core/src/hub.rs`, `crates/walldeck/src/server.rs`, `crates/walldeck/src/client.rs`, `crates/walldeck/src/main.rs`
- Test: `crates/walldeck/tests/api.rs` (or a new `crates/walldeck/tests/caretaker_api.rs`)

**Interfaces:**
- Consumes: `LlamaModel` (Task 1), `HubToolbox`, `schemas` (Task 2), `run_chat`, `Limits`, `ChatEvent`, `system_message` (Task 3); `authorize()` in server.rs.
- Produces:
  - `Hub::model_gate(&self) -> Arc<tokio::sync::Semaphore>`. It is created with 1 permit in `with_store`, and part 3's incident loop shares it. Also `Hub::model_wait(&self) -> Duration` (default 60 s) and `Hub::set_model_wait(&self, d: Duration)`, so tests can shorten the wait.
  - Request body: `struct AskBody { messages: Vec<AskMessage> }` with `AskMessage { role: String, content: String }` (`deny_unknown_fields`). Validated per Global Constraints, returning `400` with one line naming the rule broken.
  - Handler order:
    1. `authorize` (401/403);
    2. `cfg.caretaker.enabled`, else 409 with the exact message;
    3. validate the body (400);
    4. `timeout(hub.model_wait(), gate.acquire_owned())`, else 503 with the exact message;
    5. spawn a task that owns the permit and runs `run_chat(LlamaModel::new(&cfg.caretaker.model_url), HubToolbox::new(hub), schemas(&cfg), system_message(&cfg, now_unix()), history, Limits::from_config(&cfg.caretaker), &tx)` with an mpsc channel of 64;
    6. return `Sse` over the receiver, mapping `ChatEvent` to the event names and data in Global Constraints, ending the stream after `done` or `error`.
  - When the client disconnects, the SSE stream drops the receiver, `run_chat` (Task 3) notices through `events.closed()`, drops the model request and returns, the spawned task ends, and the permit is released.
  - The handler gets the model URL only through config (`model_url`); tests point it at a fake llama server.
  - `Client::ask(&self, question: &str) -> anyhow::Result<()>`: POSTs one user message with the token and reads the SSE body. `text` deltas go to stdout as they arrive (flushed). `tool` events go to stderr as `· looking at <tool> on <host>` (or `· looking at <tool>`). `error` goes to stderr and makes the command exit 1. 401/403/409/503 print the server's line and exit 1.
  - CLI: `Cmd::Ask { question: Vec<String>, #[command(flatten)] remote: Remote }`, where the words are joined with spaces. Help text: "Ask the caretaker about the homelab (read-only)."

- [ ] **Step 1: Write the failing tests**, using the existing `serve_with` helper style. The fake llama server is a small axum app on `127.0.0.1:0` that answers `/v1/chat/completions` with a scripted SSE body and can be told to delay. The config is built in code with `caretaker.enabled = true` and `model_url` set to the fake.
  - `ask_needs_token`: the server has token `t`; a POST without `Authorization` gets 401.
  - `ask_when_disabled_is_409`: `enabled = false` gets 409, and the body contains `[caretaker] enabled = false`.
  - `ask_validates_messages`: 13 messages, a last message from `assistant`, a role `system`, and a 4001-char content each get 400.
  - `ask_streams_text_then_done`: with the fake answering content "Hi" in two chunks, the response's `content-type` starts with `text/event-stream`, and the parsed events are `text`, `text`, `done` with the deltas joined to "Hi".
  - `ask_when_model_offline_streams_error`: with `model_url = "http://127.0.0.1:9"`, the events are a single `error` whose message starts with "the model is offline", arriving within 5 s.
  - `second_ask_waits_then_busy`: `hub.set_model_wait(1 s)`, and the fake delays its answer 3 s. While the first ask is in flight, the second gets 503 with the exact message after about 1 s and never reaches the fake (the fake counts 1 request).
  - `client_disconnect_releases_gate`: the fake streams one chunk and then stalls. The client reads the first event and drops the response. Within 2 s, `hub.model_gate().available_permits() == 1`, and the fake's connection was closed.
  - In `client.rs`, `sse_lines_parse`: a pure helper `parse_sse(buf: &str) -> (Vec<(String, String)>, String)` (event name, data; leftover) splits complete events on blank lines, and keeps a partial event as leftover.
- [ ] **Step 2: Run them and confirm they fail.**
- [ ] **Step 3: Implement** the gate, the handler, the route, `Client::ask` with `parse_sse`, and `Cmd::Ask`.
- [ ] **Step 4: Run** `cargo test --locked`, then clippy and fmt, and confirm they pass.
- [ ] **Step 5: Commit** with the message `caretaker: ask over the API and from the command line`.

---

### Task 5: The chat box on the settings page

**Files:**
- Create: `crates/walldeck/web/chat-model.js`, `crates/walldeck/web/chat-model.test.js`, `crates/walldeck/web/chat.js`
- Modify: `crates/walldeck/web/settings.html`, `crates/walldeck/src/server.rs` (`EMBEDDED`)

**Interfaces:**
- Consumes: the SSE events from Task 4; the token field already on the settings page (`#token`, stored as `walldeck-token`).
- Produces:
  - `chat-model.js` (ES module, no DOM), which exports:
    - `parseSse(buffer)` → `{ events: [{event, data}], rest }`, with `data` JSON-parsed (or `null` if invalid);
    - `trimHistory(messages, maxMessages = 12, maxChars = 4000)` → keeps the newest messages, drops a leading `assistant` message so the first one kept is a `user` message, and cuts each content to `maxChars`;
    - `toolLine({tool, host})` → `"looking at <tool> on <host>…"` or `"looking at <tool>…"`.
  - `chat.js`: on the settings page, a section card "Ask the caretaker". It holds a message list, a textarea, a Send button, and a short status line. Sending works like this:
    1. Disable Send.
    2. POST `/api/caretaker/ask` with the `trimHistory`'d conversation and `Authorization: Bearer <token>` when the token field is set.
    3. Read `response.body` with a reader, feeding chunks through `parseSse`.
    4. Show `tool` events as small muted lines, and append `text` deltas to the answer bubble.
    5. On `done`, re-enable Send.
    6. `error` shows in the status line in the page's error style.
    7. HTTP 401/403/409/503 show the server's text.
    - The conversation lives only in memory; a reload clears it.
  - `settings.html`: the new card goes at the end of `main`, with `<script type="module" src="chat.js">`. It follows the existing card markup and CSS variables (no new colors). The card is shown only when `/api/config` reports `caretaker.enabled`. Otherwise it shows one line: "The caretaker is off. Turn it on with [caretaker] enabled = true once the model service is installed (see README, 'Caretaker model')."
  - `server.rs`: add `chat.js` and `chat-model.js` to `EMBEDDED`.

- [ ] **Step 1: Write the failing tests** in `chat-model.test.js`:
  - `parseSse` across split chunks: feeding `"event: text\ndata: {\"delta\":\"Hi\"}\n\nevent: do"` gives one event plus `rest` starting `event: do`. Then feeding `rest + "ne\ndata: {}\n\n"` gives `done`.
  - `parseSse` with invalid JSON data gives `data: null`, with no throw.
  - `trimHistory`: given 14 messages alternating user and assistant starting with user, the result has at most 12 messages, its first is `user` and its last equals the input's last; a 5000-char content is cut to 4000.
  - `toolLine` with and without a host.
- [ ] **Step 2: Run them and confirm they fail**: `node --test crates/walldeck/web/chat-model.test.js` fails (module not found).
- [ ] **Step 3: Implement** `chat-model.js`, `chat.js`, the HTML card, and the `EMBEDDED` entries.
- [ ] **Step 4: Run** `node --test crates/walldeck/web/*.test.js` and `cargo test --locked` (the `EMBEDDED` list compiles the files in), and confirm all pass. Manually, `cargo run -p walldeck -- serve --demo --web-dir crates/walldeck/web` with `[caretaker] enabled = false` shows the "off" line on `/settings`.
- [ ] **Step 5: Commit** with the message `settings: ask the caretaker from the browser`.

---

### Task 6: The model service and setup docs

**Files:**
- Create: `deploy/walldeck-model.service`
- Modify: `README.md`, `docs/superpowers/specs/2026-12-02-caretaker-design.md` (only if a *verify* item turns out different)

**Interfaces:**
- Consumes: Global Constraints values (port, context, limits).
- Produces:
  - `deploy/walldeck-model.service`:
    - Settings: `Description=walldeck caretaker model (llama-server)`, `After=network.target`, `DynamicUser=yes`, `StateDirectory=walldeck-model`.
    - `ExecStart=/usr/local/bin/llama-server --model /usr/local/share/walldeck-model/model.gguf --host 127.0.0.1 --port 8081 --ctx-size 8192 --threads 3 --parallel 1 --jinja`.
    - Limits: `MemoryMax=3G`, `Nice=10`, `CPUWeight=20`, `Restart=on-failure`, `RestartSec=10`.
    - Hardening: `NoNewPrivileges=yes`, `ProtectSystem=strict`, `ProtectHome=yes`, `PrivateTmp=yes`, `PrivateDevices=yes`, `RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX`.
    - `[Install] WantedBy=multi-user.target`.
    - A header comment says what it is and that part 4's installer will install it.
  - A README section titled exactly "Caretaker model", covering the manual setup until part 4 automates it:
    1. Get a `llama-server` binary for arm64 (build llama.cpp, or use its release build; mark *verify*) into `/usr/local/bin`.
    2. Download a Qwen3.5-2B GGUF (Q4_K_M) into `/usr/local/share/walldeck-model/model.gguf` (*verify* the exact Hugging Face repo name; give the command shape with a placeholder, never a guessed URL).
    3. Install and enable the unit.
    4. Check with `curl -s http://127.0.0.1:8081/health`.
    5. Set `[caretaker] enabled = true`.
    6. Try `walldeck ask "is anything wrong?"`.
    - Say plainly that in this version the caretaker only looks and never changes anything, how slow answers are on a Pi 5 (a rough range, marked as an estimate), and that the wall keeps working if the model is off.
- No tests: `systemd-analyze verify deploy/walldeck-model.service` is the check. Run it if `systemd-analyze` is available. It may warn that the binary is missing, which is acceptable; any syntax error is not.

- [ ] **Step 1: Write** the unit file and the README section.
- [ ] **Step 2: Verify**: run `systemd-analyze verify deploy/walldeck-model.service 2>&1`. The only acceptable complaint is the missing `/usr/local/bin/llama-server` or the model path. Also run `sh -n` on the scripts (unchanged).
- [ ] **Step 3: Commit** with the message `caretaker: model service unit and setup guide`.

---

## After this plan

On a Pi 5 with the model installed, the owner can ask the caretaker questions from the CLI or the settings page, and it looks at walldeck's state and the outposts to answer. It cannot change anything. Part 3 adds the incident loop, records, recaps on the wall, and fixes (off at first). Before part 3, do the follow-ups in `docs/superpowers/plans/2026-12-02-caretaker-1-followups.md`.
