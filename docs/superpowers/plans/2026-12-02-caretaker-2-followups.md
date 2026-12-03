# Caretaker part 2: follow-ups

> Renamed 2026-12-03: walldeck is now Garrix. Read walldeck names here by the name map in docs/superpowers/plans/2026-12-03-garrix-rename.md.

Collected from the task reviews and the final review of part 2 (model service and read-only
chat). Nothing here blocks part 2.

## Check on the Pi (owner, first live run)

- Tool calling through llama.cpp's Qwen3.5 template (`--jinja`, `enable_thinking: false`)
  works at all: run `walldeck ask "is anything wrong?"` and look at the tools on stderr.
- The forced final turn (FINAL_NOTE sent as a user message after tool results) is accepted
  by the template, and the model does not write raw `<tool_call>` markup into its answer
  on that turn (no tools are offered then).
- Chars per token: the prompt budget (`PROMPT_CHAR_BUDGET = 18_000`, `MIN_ROOM = 300` in
  `caretaker/agent.rs`) assumes about 3 characters a token. Measure a real
  `homelab_status` plus a `logs` result through llama-server's `/tokenize`. Digits, PIDs and
  timestamps may tokenize nearer 2.5; if so, lower the budget.
- `MemoryMax=3G` with the model's mmap'd file in page cache: watch
  `systemctl status walldeck-model` memory during a chat.

## Before part 3

- Demo mode has no scripted model (spec section 8), so `serve --demo` can't exercise chat.
  Part 3 needs it for the incident loop anyway.
- `POST /api/caretaker/ask`: add a route-level `DefaultBodyLimit` (about 256 KiB); today an
  unauthenticated body is parsed up to axum's 2 MB default before the token check.
- Event sends in `run_chat` have no deadline; a stalled client could in theory hold the
  model permit. Not reachable with today's answer sizes.

## Can wait

- model.rs: a mid-stream `{"error": …}` chunk is ignored (surface its message); a mid-body
  transport error maps to `Bad` (maybe `Offline` wording); tests for parallel tool calls,
  no-`[DONE]`, finish_reason-only; misleading mid-UTF-8 comment.
- toolbox.rs: test that a long outpost result is capped; tests for odd-case and nested
  `"tool"` attempts (safe by construction today). A `homelab_status` result cut by the
  prompt budget can be invalid JSON (only near the budget).
- agent.rs: a synthesized `call_<n>` could collide with a model-chosen id; an agent-side
  deadline arm on model turns; `stops_when_receiver_dropped` could assert `== 0`; the skip
  notes can overrun the 300-char reserve by up to ~900 chars on the final turn (no schemas
  then, so it fits); `utc()` lives in backup.rs.
- `walldeck ask`: stalls on truly invalid UTF-8 (decode lossily); bare `\r` line endings;
  the 400 messages hardcode 12 and 4000; tests for a wrong token (401), no token with a bad
  body (401), disabled with a bad body (409); `Client::ask` error paths untested.
- Settings chat card: no DOM test of chat.js; a held-back trailing `\r` is not flushed at
  stream end (the reply then counts as "stopped early", which is safe).
- Read tools with bad arguments still show a "looking at …" line.
