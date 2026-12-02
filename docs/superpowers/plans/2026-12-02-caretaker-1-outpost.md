# Caretaker, part 1: the outpost — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Every machine can run `walldeck outpost`, reachable only through a forced-command SSH key, which answers a fixed set of read-only questions and performs four safe fixes under its own deny list and rate limits; the Pi can call it with `walldeck outpost-call`.

**Architecture:** All outpost logic lives in a new `walldeck_core::outpost` module: a JSON protocol, a local policy file, a rate-limit ledger, and tools that run fixed programs through an `Exec` trait (faked in tests). The `walldeck outpost` subcommand reads one request from stdin and writes one response to stdout; the Pi side opens `ssh -i <caretaker key> walldeck-outpost@host` and pipes the request in. `install.sh --outpost KEY` sets a machine up.

**Tech Stack:** Rust (edition 2024, 1.88), tokio, serde/serde_json, toml, clap; POSIX sh for install.sh.

**Spec:** `docs/superpowers/specs/2026-12-02-caretaker-design.md` (sections 2 and 6; this is rollout step 1 plus the outpost half of the fixes). Parts 2–4 (model service and chat, caretaker loop and recaps, Pi install) get their own plans.

## Global Constraints

- Rust 1.88, edition 2024; `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --locked`, and `sh -n` on every shell script must pass (CI, `.github/workflows`).
- Every new `.rs` file starts with `// SPDX-License-Identifier: GPL-3.0-or-later`.
- Config structs use `#[serde(deny_unknown_fields)]` like the rest of `config.rs`; mistakes serde can't catch go in `Config::problems()`.
- The outpost never runs a shell command built from request data. Programs are fixed; request data reaches them only as single validated argv entries.
- Unit names match `^[A-Za-z0-9@._:-]+$`, do not start with `-`, are at most 128 bytes; a name with no `.` gets `.service` appended.
- Built-in deny list, which local policy cannot lift: `sshd.service`, `ssh.service`, `networking.service`, `NetworkManager*`, `dhcpcd*`, `wpa_supplicant*`, `iwd.service`, `connman*`, `systemd-*`, `dbus*`, `walldeck*`, `getty@*`, `serial-getty@*`, `autovt@*`, `user@*`, `display-manager.service`, `gdm.service`, `gdm3.service`, `sddm.service`, `lightdm.service`. `restart_unit` and `start_job` resolve the name with `systemctl show -p Id -p Names --value -- <unit>` and check the requested name, the `Id` and every name in `Names` against it; they act on the `Id`.
- Rate limits (outpost side): same unit restarted at most 2 times per 3600 s; `vacuum_journal` and `clean_package_cache` each at most once per 21600 s; same unit started by `start_job` at most 2 times per 3600 s.
- `logs` returns at most 100 lines; `disk_usage` at most 15 entries; `top_processes` 10 per list.
- Journal vacuum floor default `500M`.
- Paths: binary `/usr/local/bin/walldeck`; policy `/etc/walldeck-outpost/outpost.toml`; ledger `/var/lib/walldeck-outpost/ledger.json`; outpost user `walldeck-outpost`; Pi key default `/var/lib/walldeck/caretaker_key`.

## Review Focus

1. Unit names shaped like options or paths (`-H`, `--now`, `../x`, `a b`, `nginx` without a suffix, `getty@tty1`): options and paths refused, bare names get `.service`, templates pass validation but hit the deny list when denied. → Task 1 and Task 2 tests.
2. Two calls arriving at once (chat and an incident both restart the same unit): the ledger is locked, so the third restart in an hour is refused even under a race. → Task 3 `concurrent_restarts_respect_limit`.
3. A missing, unreadable or garbled `outpost.toml` or `ledger.json`: missing policy means defaults; garbled policy or ledger refuses every fix with a message naming the file, while read-only tools keep working. → Task 2 and Task 3 tests.
4. Huge or slow output (`du` on a 10 TB mount, a journal of 2,000-character lines): the command is killed at its timeout and the answer says `truncated: true` or names the timeout instead of hanging the SSH call. → Task 4 tests.
5. A Pi newer than the outpost (a tool the outpost doesn't know): refused as `unknown tool`, and every response carries the outpost's `version`, so the Pi can say "update the outpost on X". → Task 1 and Task 6 tests.

---

## File Structure

- Create `crates/walldeck-core/src/outpost/mod.rs`: module docs, `pub mod` lines, `handle()` (request → response with policy, ledger and exec).
- Create `crates/walldeck-core/src/outpost/protocol.rs`: `Request`, `Response`, `Refusal`, unit-name validation, request parsing.
- Create `crates/walldeck-core/src/outpost/policy.rs`: local policy file and the deny list.
- Create `crates/walldeck-core/src/outpost/ledger.rs`: rate limits on disk with a file lock.
- Create `crates/walldeck-core/src/outpost/exec.rs`: `Exec` trait, `SystemExec`, `FakeExec` (cfg(test) or `pub` behind a `testing` helper used by tests).
- Create `crates/walldeck-core/src/outpost/read.rs`: the six read-only tools.
- Create `crates/walldeck-core/src/outpost/fix.rs`: the four fixes.
- Create `crates/walldeck-core/src/outpost/client.rs`: Pi side: build the ssh command, call, parse.
- Modify `crates/walldeck-core/src/lib.rs`: `pub mod outpost;`.
- Modify `crates/walldeck-core/src/config.rs`: `Host.outpost`, `Checkin.unit`, `[caretaker] outpost_key`, problems.
- Modify `crates/walldeck-core/Cargo.toml`: add `libc = "0.2"` (for `flock`).
- Modify `crates/walldeck/src/main.rs`: `Outpost` (hidden) and `OutpostCall` subcommands.
- Modify `install.sh`, `walldeck.example.toml`, `README.md`; update the spec's install and request lines (Task 7).

---

### Task 1: Protocol and validation

**Files:**
- Create: `crates/walldeck-core/src/outpost/mod.rs`, `crates/walldeck-core/src/outpost/protocol.rs`
- Modify: `crates/walldeck-core/src/lib.rs`

**Interfaces:**
- Produces:
  - `pub enum Request` with `#[serde(tag = "tool", content = "args", rename_all = "snake_case", deny_unknown_fields)]`, variants:
    `Overview`, `UnitStatus { unit: String }`, `Logs { unit: Option<String>, priority: Option<Priority>, since_minutes: Option<u32> }`, `TopProcesses`, `DiskUsage { mount: String }`, `CleanupEstimate`, `RestartUnit { unit: String }`, `VacuumJournal`, `CleanPackageCache`, `StartJob { unit: String }`.
  - `pub enum Priority { Err, Warning, Notice, Info }` (snake_case; maps to journalctl `-p err|warning|notice|info`).
  - `impl Request { pub fn is_fix(&self) -> bool; pub fn name(&self) -> &'static str }`.
  - `pub struct Response { pub version: String, pub ok: bool, #[serde(skip_serializing_if = "Option::is_none")] pub data: Option<serde_json::Value>, #[serde(skip_serializing_if = "Option::is_none")] pub refused: Option<Refusal>, #[serde(skip_serializing_if = "Option::is_none")] pub error: Option<String> }` (Serialize + Deserialize). `version` is `env!("CARGO_PKG_VERSION")`.
  - `pub enum Refusal { UnknownTool(String), BadRequest(String), Denied(String), FixesOff, RateLimited { retry_after_secs: u64 }, PolicyBroken(String), LedgerBroken(String) }` (Serialize/Deserialize, `tag = "kind", content = "detail"`, snake_case; `Display` gives one plain sentence each).
  - `impl Response { pub fn data(v: serde_json::Value) -> Response; pub fn refused(r: Refusal) -> Response; pub fn error(msg: impl Into<String>) -> Response }`.
  - `pub fn unit_name(raw: &str) -> Result<String, Refusal>`: validates per Global Constraints, appends `.service` when there is no `.`.
  - `pub const MAX_REQUEST_BYTES: usize = 16 * 1024;`
  - `pub fn parse_request(bytes: &[u8]) -> Result<Request, Refusal>`: over the size limit → `BadRequest`; JSON whose `tool` is a string not in the list → `UnknownTool(name)`; any other shape error → `BadRequest`; then every `unit` field goes through `unit_name` (normalized in place); `since_minutes` outside `1..=1440` → `BadRequest`; `mount` must start with `/` and contain no `..` segment.

- [ ] **Step 1: Write the failing tests** in `protocol.rs` `#[cfg(test)] mod tests`:

```rust
#[test]
fn unit_names() {
    assert_eq!(unit_name("nginx").unwrap(), "nginx.service");
    assert_eq!(unit_name("backup.timer").unwrap(), "backup.timer");
    assert_eq!(unit_name("getty@tty1").unwrap(), "getty@tty1.service");
    for bad in ["", "-H", "--now", "../x", "a b", "a;b", "a/b", &"x".repeat(129)] {
        assert!(matches!(unit_name(bad), Err(Refusal::BadRequest(_))), "{bad:?}");
    }
}

#[test]
fn parses_and_normalizes() {
    let r = parse_request(br#"{"tool":"restart_unit","args":{"unit":"nginx"}}"#).unwrap();
    assert_eq!(r, Request::RestartUnit { unit: "nginx.service".into() });
    assert!(r.is_fix());
    assert_eq!(parse_request(br#"{"tool":"overview"}"#).unwrap(), Request::Overview);
}

#[test]
fn refuses_unknown_and_malformed() {
    assert_eq!(
        parse_request(br#"{"tool":"reboot"}"#).unwrap_err(),
        Refusal::UnknownTool("reboot".into())
    );
    assert!(matches!(parse_request(b"not json"), Err(Refusal::BadRequest(_))));
    assert!(matches!(
        parse_request(br#"{"tool":"logs","args":{"since_minutes":0}}"#),
        Err(Refusal::BadRequest(_))
    ));
    assert!(matches!(
        parse_request(br#"{"tool":"disk_usage","args":{"mount":"/var/../etc"}}"#),
        Err(Refusal::BadRequest(_))
    ));
    assert!(matches!(
        parse_request(br#"{"tool":"overview","args":{},"extra":1}"#),
        Err(Refusal::BadRequest(_))
    ));
    assert!(matches!(
        parse_request(&vec![b' '; MAX_REQUEST_BYTES + 1]),
        Err(Refusal::BadRequest(_))
    ));
}

#[test]
fn response_carries_version() {
    let j = serde_json::to_value(Response::refused(Refusal::FixesOff)).unwrap();
    assert_eq!(j["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(j["ok"], false);
    assert_eq!(j["refused"]["kind"], "fixes_off");
}
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p walldeck-core outpost::protocol`
Expected: compile error (module missing).

- [ ] **Step 3: Implement** `protocol.rs` and `mod.rs` (`pub mod protocol;` only for now), add `pub mod outpost;` to `lib.rs`. For `UnknownTool`, parse into `serde_json::Value` first, read `tool`, and check it against `Request`'s names before the typed parse.

- [ ] **Step 4: Run the tests**

Run: `cargo test -p walldeck-core outpost::protocol`
Expected: 4 passed.

- [ ] **Step 5: Commit**

```bash
git add crates/walldeck-core/src/lib.rs crates/walldeck-core/src/outpost
git commit -m "outpost: request protocol and validation"
```

---

### Task 2: Local policy and the deny list

**Files:**
- Create: `crates/walldeck-core/src/outpost/policy.rs`

**Interfaces:**
- Consumes: `Refusal`, `unit_name` (Task 1).
- Produces:
  - `pub struct Policy { pub fixes: bool /* default true */, pub deny: Vec<String>, pub restart_allow: Vec<String>, pub start_allow: Vec<String>, pub journal_floor: String /* default "500M" */ }` (`Deserialize`, `deny_unknown_fields`, `default`).
  - `pub const BUILTIN_DENY: &[&str]` = the Global Constraints list.
  - `pub enum Loaded { Ok(Policy), Broken(String) }`; `pub fn load(path: &Path) -> Loaded`: missing file → `Ok(Policy::default())`; unreadable or invalid → `Broken("<path>: <reason>")`. `journal_floor` must match `^[0-9]+[KMG]$`, else `Broken`. Entries in `deny`/`restart_allow`/`start_allow` that fail `unit_name` (patterns may end in `*`; check the part before it) → `Broken`.
  - `pub fn matches(pattern: &str, unit: &str) -> bool`: exact match, or a trailing `*` is a prefix match. Nothing else.
  - `impl Policy { pub fn denied(&self, unit: &str) -> bool /* BUILTIN_DENY or deny */; pub fn may_restart(&self, unit: &str, currently_failed: bool) -> Result<(), Refusal>; pub fn may_start(&self, unit: &str) -> Result<(), Refusal> }`. Order of checks in both: `!fixes` → `FixesOff`; `denied` → `Denied`; restart needs `currently_failed || restart_allow` match; start needs a `start_allow` match; otherwise `Denied` with a sentence naming the rule.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn builtin_deny_cannot_be_lifted() {
    let p: Policy = toml::from_str(r#"restart_allow = ["sshd.service", "walldeck.service"]"#).unwrap();
    assert!(matches!(p.may_restart("sshd.service", true), Err(Refusal::Denied(_))));
    assert!(matches!(p.may_restart("walldeck-kiosk.service", true), Err(Refusal::Denied(_))));
    assert!(matches!(p.may_restart("systemd-journald.service", true), Err(Refusal::Denied(_))));
    assert!(matches!(p.may_restart("getty@tty1.service", true), Err(Refusal::Denied(_))));
}

#[test]
fn restart_rules() {
    let p: Policy = toml::from_str(r#"restart_allow = ["nginx.service"]
deny = ["postgresql*"]"#).unwrap();
    assert!(p.may_restart("nginx.service", false).is_ok());
    assert!(p.may_restart("jellyfin.service", true).is_ok());      // failed: allowed
    assert!(p.may_restart("jellyfin.service", false).is_err());    // running, not listed
    assert!(p.may_restart("postgresql@16.service", true).is_err()); // local deny
}

#[test]
fn fixes_off_wins() {
    let p: Policy = toml::from_str("fixes = false").unwrap();
    assert_eq!(p.may_restart("nginx.service", true), Err(Refusal::FixesOff));
}

#[test]
fn start_needs_listing() {
    let p: Policy = toml::from_str(r#"start_allow = ["nightly-backup.service"]"#).unwrap();
    assert!(p.may_start("nightly-backup.service").is_ok());
    assert!(p.may_start("other.service").is_err());
}

#[test]
fn load_missing_and_broken() {
    let dir = std::env::temp_dir().join(format!("outpost-policy-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    assert!(matches!(load(&dir.join("none.toml")), Loaded::Ok(p) if p.fixes && p.journal_floor == "500M"));
    let bad = dir.join("bad.toml");
    std::fs::write(&bad, "fixes = maybe").unwrap();
    assert!(matches!(load(&bad), Loaded::Broken(m) if m.contains("bad.toml")));
    std::fs::write(&bad, r#"journal_floor = "lots""#).unwrap();
    assert!(matches!(load(&bad), Loaded::Broken(_)));
    std::fs::write(&bad, r#"deny = ["-x"]"#).unwrap();
    assert!(matches!(load(&bad), Loaded::Broken(_)));
}
```

- [ ] **Step 2: Run them to see them fail**: `cargo test -p walldeck-core outpost::policy` → compile error.
- [ ] **Step 3: Implement `policy.rs`**; add `pub mod policy;` to `outpost/mod.rs`.
- [ ] **Step 4: Run**: `cargo test -p walldeck-core outpost::policy` → 5 passed.
- [ ] **Step 5: Commit**: `git commit -m "outpost: local policy and built-in deny list"`

---

### Task 3: The rate-limit ledger

**Files:**
- Create: `crates/walldeck-core/src/outpost/ledger.rs`
- Modify: `crates/walldeck-core/Cargo.toml` (`libc = "0.2"`)

**Interfaces:**
- Consumes: `Refusal`, `Request` (Task 1).
- Produces:
  - `pub struct Limit { pub max: usize, pub window_secs: u64 }`.
  - `pub fn limit_for(req: &Request) -> Option<(String, Limit)>`: key and limit for fixes, `None` for read-only. Keys: `restart:<unit>` (2/3600), `vacuum_journal` (1/21600), `clean_package_cache` (1/21600), `start:<unit>` (2/3600).
  - `pub fn take(path: &Path, key: &str, limit: Limit, now: u64) -> Result<(), Refusal>`: opens (creating, mode 0600, parent dir 0700) the ledger file, holds `libc::flock(fd, LOCK_EX)` for the whole read-modify-write, counts entries for `key` with `now.saturating_sub(t) < window_secs` (an entry in the future counts as recent), refuses with `RateLimited { retry_after_secs }` (seconds until the oldest counted entry leaves the window) when `count >= max`, otherwise appends `now` and writes back. Entries older than 24 h are dropped on write. Empty file = empty ledger. Unparseable file → `LedgerBroken("<path>: <reason>")` and the file is left untouched.
  - File format: `{"<key>": [unix_secs, ...], ...}`.
- An attempt is recorded before the fix runs, so a failed fix still counts.

- [ ] **Step 1: Write the failing tests**

```rust
fn tmp(name: &str) -> PathBuf { /* temp_dir()/outpost-ledger-<pid>-<name>/ledger.json, dir removed first */ }

#[test]
fn limits_per_key_and_window() {
    let p = tmp("window");
    let l = Limit { max: 2, window_secs: 3600 };
    assert!(take(&p, "restart:a.service", l, 1000).is_ok());
    assert!(take(&p, "restart:a.service", l, 1100).is_ok());
    assert_eq!(
        take(&p, "restart:a.service", l, 1200),
        Err(Refusal::RateLimited { retry_after_secs: 3400 })
    );
    assert!(take(&p, "restart:b.service", l, 1200).is_ok());
    assert!(take(&p, "restart:a.service", l, 4600).is_ok()); // first entry aged out
}

#[test]
fn clock_going_backwards_still_counts() {
    let p = tmp("clock");
    let l = Limit { max: 1, window_secs: 21600 };
    take(&p, "vacuum_journal", l, 50_000).unwrap();
    assert!(matches!(take(&p, "vacuum_journal", l, 10_000), Err(Refusal::RateLimited { .. })));
}

#[test]
fn garbled_ledger_refuses_and_is_kept() {
    let p = tmp("garbled");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, "{oops").unwrap();
    let l = Limit { max: 2, window_secs: 3600 };
    assert!(matches!(take(&p, "x", l, 1), Err(Refusal::LedgerBroken(_))));
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "{oops");
}

#[test]
fn concurrent_restarts_respect_limit() {
    let p = tmp("race");
    let l = Limit { max: 2, window_secs: 3600 };
    let ok = std::thread::scope(|s| {
        (0..8).map(|_| s.spawn(|| take(&p, "restart:a.service", l, 1000).is_ok()))
            .collect::<Vec<_>>().into_iter().filter(|h| h.join().unwrap()).count()
    });
    assert_eq!(ok, 2);
}

#[test]
fn limits_match_spec() {
    let r = limit_for(&Request::RestartUnit { unit: "a.service".into() }).unwrap();
    assert_eq!((r.0.as_str(), r.1.max, r.1.window_secs), ("restart:a.service", 2, 3600));
    assert_eq!(limit_for(&Request::VacuumJournal).unwrap().1.window_secs, 21600);
    assert!(limit_for(&Request::Overview).is_none());
}
```

- [ ] **Step 2: Run them to see them fail**: `cargo test -p walldeck-core outpost::ledger` → compile error.
- [ ] **Step 3: Implement `ledger.rs`** (`Limit` derives `Clone, Copy`); add `libc` to `walldeck-core/Cargo.toml`; `pub mod ledger;`.
- [ ] **Step 4: Run**: `cargo test -p walldeck-core outpost::ledger` → 5 passed, and `cargo clippy --locked --all-targets -- -D warnings` clean.
- [ ] **Step 5: Commit**: `git commit -m "outpost: rate-limit ledger with a file lock"`

---

### Task 4: Running programs, and the read-only tools

**Files:**
- Create: `crates/walldeck-core/src/outpost/exec.rs`, `crates/walldeck-core/src/outpost/read.rs`

**Interfaces:**
- Consumes: `Request`, `Priority` (Task 1); `crate::metrics::{SNIPPET, parse}`.
- Produces:
  - `pub struct Output { pub code: i32, pub stdout: String, pub stderr: String, pub truncated: bool, pub timed_out: bool }`.
  - `pub trait Exec: Sync { fn run(&self, program: &str, args: &[String], timeout: Duration) -> impl Future<Output = std::io::Result<Output>> + Send; }`.
  - `pub struct SystemExec;` implements it with `tokio::process::Command` (no shell), `env("LC_ALL", "C")`, stdin null, `kill_on_drop(true)`; stdout kept up to `MAX_OUTPUT_BYTES = 256 * 1024` (rest discarded, `truncated = true`); on timeout the child is killed and whatever was read is returned with `timed_out = true` (not an `Err`).
  - `pub struct FakeExec` (`pub`, documented "for tests"): `FakeExec::new()`, `.on(program, args_prefix: &[&str], Output)` scripts a reply; `.calls() -> Vec<(String, Vec<String>)>` records argv; an unscripted call returns `Output { code: 127, .. }`.
  - `pub async fn run_read(req: &Request, exec: &impl Exec) -> Result<serde_json::Value, String>` handles the six read-only variants (panics are not allowed; a fix variant returns `Err("not a read-only tool")`).

  Exact commands (timeouts 10 s unless noted):
  - `overview`: `sh -c SNIPPET` → `metrics::parse` → `{uptime_secs, load, mem_total_kb, mem_avail_kb, swap_total_kb, swap_free_kb, disks:[{mount, used_kb, size_kb, used_pct}], failed_units:[...]}`; failed units from `systemctl list-units --failed --plain --no-legend --no-pager` (first column).
  - `unit_status`: `systemctl show <unit> --no-pager -p Id,LoadState,ActiveState,SubState,Result,NRestarts,ExecMainStatus,ActiveEnterTimestamp,InactiveEnterTimestamp,UnitFileState` → object of those keys.
  - `logs`: `journalctl --no-pager -o short-iso -n 300 [-u <unit>] [-p <prio>] --since -<N>min` (N default 60) → consecutive identical messages (ignoring the timestamp) merged with a `×count` suffix, each line cut to 300 chars, last 100 kept → `{lines:[...], truncated}`.
  - `top_processes`: `ps -eo pid,user,comm,%cpu,%mem,rss --no-headers --sort=-%cpu` and the same with `--sort=-rss` → `{by_cpu:[10], by_mem:[10]}`.
  - `disk_usage`: `mount` must equal a mount from `overview`'s `disks` (else `Err("not a mounted filesystem: …")`); `du -x -B1 -d 2 -- <mount>` with a 30 s timeout → top 15 by size `{entries:[{path, bytes}], timed_out, truncated}`.
  - `cleanup_estimate`: `journalctl --disk-usage` (parse bytes) and `du -s -B1 --` of whichever exists of `/var/cache/pacman/pkg`, `/var/cache/dnf`, `/var/cache/apt/archives` → `{journal_bytes, package_cache_bytes, package_cache_dir}`.

- [ ] **Step 1: Write the failing tests** in `read.rs`, using `FakeExec` with canned outputs:
  - `logs_dedupes_caps_and_cuts`: 400 lines where lines 1–50 are the same message → one line ending `×50`; result has 100 lines; a 2,000-char line comes back as 300 chars; argv contains `["-u","nginx.service","-p","err","--since","-60min"]`.
  - `logs_argv_never_contains_unvalidated_text`: `Logs { unit: None, priority: None, since_minutes: Some(5) }` → argv has no `-u`/`-p` and has `--since -5min`.
  - `overview_parses_snippet_and_failed_units`: canned `SNIPPET` output (copy a fixture from `metrics.rs` tests) plus two failed units → `failed_units == ["a.service","b.service"]` and `disks[0].used_pct` computed.
  - `disk_usage_rejects_unknown_mount`: `/nope` → `Err` containing `"not a mounted filesystem"`, and `du` never called.
  - `disk_usage_reports_timeout`: fake `du` with `timed_out: true` and partial output → `Ok` with `"timed_out": true` and the partial entries.
  - `fix_is_not_read`: `run_read(&Request::VacuumJournal, …)` → `Err`.
  And in `exec.rs`:
  - `system_exec_times_out`: `SystemExec.run("sleep", &["5".into()], 100ms)` → `timed_out == true` within 1 s.
  - `system_exec_caps_output`: `SystemExec.run("head", &["-c".into(), "400000".into(), "/dev/zero".into()], 5s)` → `stdout.len() <= MAX_OUTPUT_BYTES` and `truncated`.
- [ ] **Step 2: Run them to see them fail**: `cargo test -p walldeck-core outpost::` → compile errors.
- [ ] **Step 3: Implement `exec.rs` and `read.rs`**; `pub mod exec; pub mod read;`.
- [ ] **Step 4: Run**: `cargo test -p walldeck-core outpost::` → all pass.
- [ ] **Step 5: Commit**: `git commit -m "outpost: read-only tools behind an Exec seam"`

---

### Task 5: The four fixes, and `handle()`

**Files:**
- Create: `crates/walldeck-core/src/outpost/fix.rs`
- Modify: `crates/walldeck-core/src/outpost/mod.rs`

**Interfaces:**
- Consumes: Tasks 1–4.
- Produces:
  - `pub async fn run_fix(req: &Request, policy: &Policy, ledger: &Path, exec: &impl Exec, now: u64) -> Result<serde_json::Value, Refusal>`; order for each fix: policy check → `ledger::take` → run → report. A command that runs and fails returns `Ok({ "done": false, "exit": code, "stderr": … })` (the attempt still counts).
    - `restart_unit`: `systemctl is-failed --quiet <unit>` (exit 0 = failed) → `policy.may_restart(unit, failed)` → `systemctl restart <unit>` (60 s) → then `systemctl is-active <unit>` → `{done, active_after: "active"|…}`.
    - `vacuum_journal`: `policy.fixes` else `FixesOff` → `journalctl --vacuum-size=<journal_floor>` (60 s) → `{done, journal_bytes_before, journal_bytes_after}` (both from `journalctl --disk-usage`).
    - `clean_package_cache`: `policy.fixes` → family from `/etc/os-release` (`ID`/`ID_LIKE`, reuse `metrics` parsing if exposed, else read the file): arch → `paccache -rk2` (if `paccache` is missing: `Ok({done:false, reason:"paccache not installed (pacman-contrib)"})`), rhel/fedora → `dnf clean packages`, debian/ubuntu → `apt-get clean`, else `Denied("unknown distribution")`; 120 s → `{done, bytes_before, bytes_after}`.
    - `start_job`: `policy.may_start(unit)` → `systemctl start --no-block <unit>` → `{done, started: true}`.
  - `pub async fn handle(bytes: &[u8], policy: &Loaded, ledger: &Path, exec: &impl Exec, now: u64) -> Response`: parse → read-only tools run even when the policy is `Broken`; fixes with `Broken(m)` → `PolicyBroken(m)`; otherwise dispatch. `Err(String)` from reads becomes `Response::error`.

- [ ] **Step 1: Write the failing tests** in `fix.rs` (FakeExec, temp ledger):
  - `restart_failed_unit_runs_and_reports`: `is-failed` exit 0, `restart` exit 0, `is-active` prints `active` → `{done:true, active_after:"active"}`; `calls()` has exactly `systemctl is-failed --quiet x.service`, `systemctl restart x.service`, `systemctl is-active x.service`.
  - `restart_running_unlisted_is_denied_and_not_counted`: `is-failed` exit 1, no `restart_allow` → `Err(Denied)`, no `restart` call, and two later allowed restarts of a failed unit still succeed (the denial did not use up the limit).
  - `third_restart_in_an_hour_is_refused`: three calls at `now`, `now+10`, `now+20` → third `RateLimited`, and `restart` was called twice.
  - `failed_restart_still_counts`: `restart` exit 1 → `Ok({done:false, exit:1, …})`, then two more → the third attempt overall is `RateLimited`.
  - `broken_policy_blocks_fixes_not_reads`: `handle` with `Loaded::Broken("x")`: `restart_unit` → `refused.kind == "policy_broken"`; `overview` → `ok == true`.
  - `fixes_off_blocks_every_fix`: `fixes = false` → each of the four fixes refused `FixesOff`, no program run.
  - `unknown_distribution_denied` and `paccache_missing_reported`.
  - `handle_unknown_tool_has_version`: `{"tool":"reboot"}` → `ok:false`, `refused.kind == "unknown_tool"`, `version` set.
- [ ] **Step 2: Run them to see them fail**: `cargo test -p walldeck-core outpost::fix` → compile error.
- [ ] **Step 3: Implement `fix.rs` and `handle`**.
- [ ] **Step 4: Run**: `cargo test -p walldeck-core outpost::` → all pass.
- [ ] **Step 5: Commit**: `git commit -m "outpost: safe fixes under policy and rate limits"`

---

### Task 6: `walldeck outpost`, the Pi-side client, and `walldeck outpost-call`

**Files:**
- Create: `crates/walldeck-core/src/outpost/client.rs`
- Modify: `crates/walldeck-core/src/config.rs`, `crates/walldeck-core/src/remote.rs`, `crates/walldeck/src/main.rs`, `walldeck.example.toml`
- Test: `crates/walldeck-core/src/outpost/client.rs`, `config.rs` tests, `crates/walldeck/tests/api.rs` is untouched.

**Interfaces:**
- Consumes: `handle`, `Request`, `Response` (Tasks 1–5); `remote::{Target, poll_opts, classify_ssh_failure, RunError}`.
- Produces:
  - Config: `Host.outpost: bool` (default false); `Checkin.unit: Option<String>`; `Config.caretaker: Caretaker` with `pub struct Caretaker { pub outpost_key: PathBuf /* default /var/lib/walldeck/caretaker_key */ }` (`deny_unknown_fields, default`); add `"caretaker"` nowhere in `PANELS` yet. `problems()`: a `checkin.unit` that fails `outpost::protocol::unit_name` → `check-in "<name>": unit "<unit>" is not a valid unit name`; a `checkin.unit` whose `host` is missing or names a host without `outpost = true` → `check-in "<name>": unit needs host = a [[host]] with outpost = true`.
  - `pub const OUTPOST_USER: &str = "walldeck-outpost";` `pub const CALL_TIMEOUT: Duration = Duration::from_secs(150);` (longer than the slowest fix).
  - `pub fn outpost_cmd(host: &Host, cfg: &Config) -> tokio::process::Command`: `ssh <poll_opts> -o IdentitiesOnly=yes -i <outpost_key> [-p port] -- walldeck-outpost@<address> outpost`, stdin piped, `kill_on_drop`. The remote command text is ignored by the forced command; it is fixed anyway.
  - `pub async fn call(host: &Host, cfg: &Config, req: &Request) -> Result<Response, RunError>`: writes `serde_json::to_vec(req)` to stdin, closes it, waits up to `CALL_TIMEOUT`; exit 255 → `classify_ssh_failure`; stdout that isn't a `Response` → `RunError::Failed { code, stderr: "outpost answered something that isn't JSON: <first 200 chars>" }`. A host with `outpost = false` → `RunError::Unreachable("no outpost configured on <name>")` without running ssh.
  - `Request` derives `Serialize` as well (same tagging) so the client can send it.
  - CLI: `Cmd::Outpost` (`#[command(hide = true)]`): reads at most `MAX_REQUEST_BYTES + 1` bytes from stdin, calls `handle` with `policy::load("/etc/walldeck-outpost/outpost.toml")`, ledger `/var/lib/walldeck-outpost/ledger.json`, `SystemExec`, `now_unix()`; prints the `Response` as one JSON line; exit code 0 always (the answer is in the JSON). Logs one line per request to the journal by running `logger -t walldeck-outpost -p auth.notice "<tool> <ok|refused:kind|error>"` (failures to log are ignored). Paths overridable by env `WALLDECK_OUTPOST_POLICY` / `WALLDECK_OUTPOST_LEDGER` for testing.
  - CLI: `Cmd::OutpostCall { host: String, tool: String, args: Option<String> }`: loads the config, finds the host by name (error lists known hosts with `outpost = true`), builds `{"tool": tool, "args": args_json}` and runs it through `parse_request` locally first (so typos are caught before ssh), calls `call`, prints the response pretty.

- [ ] **Step 1: Write the failing tests**
  - `client::tests::command_shape`: for a host `rhel` at `10.0.0.5`, port 2222, key `/k` → argv contains `-i /k`, `IdentitiesOnly=yes`, `BatchMode=yes`, `-p 2222`, and after `--`: `walldeck-outpost@10.0.0.5`, `outpost`. Program is `ssh`; the configured `ssh_user` is *not* used.
  - `client::tests::host_without_outpost_is_refused_locally`: `call` on `outpost = false` → `Err(RunError::Unreachable(m))` with `m` containing `no outpost configured`.
  - `client::tests::round_trip_through_handle`: a `Request` serialized by the client parses back with `parse_request` to the same value (every variant).
  - `config::tests::checkin_unit_rules`: `unit = "-x"` → problem mentions `not a valid unit name`; `unit = "backup"` with `host` naming a host without `outpost` → problem mentions `outpost = true`; valid case → no problems.
  - In `crates/walldeck/tests/` a new `outpost_cli.rs`: run the built binary (`env!("CARGO_BIN_EXE_walldeck")`) as `walldeck outpost` with `WALLDECK_OUTPOST_POLICY`/`_LEDGER` pointing into a temp dir and stdin `{"tool":"reboot"}` → stdout parses as `Response` with `refused.kind == "unknown_tool"`; stdin `{"tool":"logs","args":{"since_minutes":5}}` → `ok == true` (journalctl is available in CI on ubuntu; if `journalctl` is missing the test asserts `error` is set instead of panicking).
- [ ] **Step 2: Run them to see them fail**: `cargo test` → compile errors.
- [ ] **Step 3: Implement** config fields and problems, `client.rs`, the two subcommands. Add to `walldeck.example.toml` after the hosts: a commented `outpost = true` line on `rhel-server` with one comment line pointing to the README section, and `# unit = "nightly-backup.service"   # lets the caretaker rerun it` under the check-in example.
- [ ] **Step 4: Run**: `cargo test --locked && cargo clippy --locked --all-targets -- -D warnings && cargo fmt --check` → all pass; `cargo run -p walldeck -- check-config --config walldeck.example.toml` → OK.
- [ ] **Step 5: Commit**: `git commit -m "outpost: walldeck outpost, Pi-side client and outpost-call"`

---

### Task 7: Setting a machine up: `install.sh --outpost`

**Files:**
- Modify: `install.sh`, `README.md`, `docs/superpowers/specs/2026-12-02-caretaker-design.md`

**Interfaces:**
- Consumes: the release download and checksum logic already in `install.sh`; `walldeck outpost` (Task 6).
- Produces: `sudo sh install.sh --outpost "<ssh public key>"` (also via the README's `curl … | sudo sh -s -- --outpost "<key>"`), and `--outpost-remove`.

  `--outpost KEY` does, and nothing else (no service, no config):
  1. Refuses unless `KEY` matches `^ssh-ed25519 [A-Za-z0-9+/=]+( [^\"]*)?$` (no quotes, so it can't break out of `authorized_keys` options).
  2. Installs the binary to `/usr/local/bin/walldeck` with the existing download/verify path (or `--from-source`).
  3. Creates system user `walldeck-outpost` (`useradd --system --create-home --home-dir /var/lib/walldeck-outpost --shell /bin/sh`; reuse if present), `chmod 700` its home.
  4. Writes `/var/lib/walldeck-outpost/.ssh/authorized_keys` (dir 700, file 600, owned by the user) with exactly one line:
     `restrict,command="sudo -n /usr/local/bin/walldeck outpost" <KEY>`
  5. Writes `/etc/sudoers.d/walldeck-outpost` (mode 440) with exactly
     `walldeck-outpost ALL=(root) NOPASSWD: /usr/local/bin/walldeck outpost`
     after checking it with `visudo -cf`; on failure removes it and exits non-zero.
  6. Creates `/etc/walldeck-outpost/outpost.toml` only if absent, from a heredoc with every field commented and its default shown, plus a line saying the built-in deny list can't be lifted.
  7. Prints: `Outpost ready. From the Pi: walldeck outpost-call <this host's name in walldeck.toml> overview` and reminds to set `outpost = true` on the host.

  `--outpost-remove`: deletes the sudoers file, the user and its home, and leaves `/etc/walldeck-outpost/outpost.toml` unless `--purge`.

  README: a section "Letting the caretaker reach a machine (outposts)" with the Pi-side key step for now (until part 4 automates it):
  `sudo -u walldeck ssh-keygen -t ed25519 -N '' -C walldeck-caretaker -f /var/lib/walldeck/caretaker_key`, then `cat /var/lib/walldeck/caretaker_key.pub`, the `--outpost` line per machine, `outpost = true` in the config, and `walldeck outpost-call <host> overview` to test. Say plainly what the key can and cannot do.

  Spec edits: section 2's request line becomes "Requests arrive as one JSON object on stdin (sudo clears `SSH_ORIGINAL_COMMAND`)", and every mention of `deploy/add-outpost.sh` (sections 2 and 7) becomes `install.sh --outpost KEY` (`--outpost-remove` to undo).

  No automated test: `useradd` and `visudo` need a real system, so Steps 3–4 are the gate (CI already runs `sh -n install.sh`).

- [ ] **Step 2: Implement** the `install.sh` options and the README section; edit the spec lines.
- [ ] **Step 3: Verify syntax and a refusal**: `sh -n install.sh` → no output; `sudo sh install.sh --outpost 'ssh-ed25519 AAAA" x'` → exits non-zero with a message about the key, and nothing created (`id walldeck-outpost` fails if it didn't exist before).
- [ ] **Step 4: Verify on a real machine** (owner's desk machine or a VM; needs the owner's go-ahead since it creates a user and a sudoers file): run `--outpost` with a test key; then from the same machine `ssh -i <test key> walldeck-outpost@localhost` with stdin `{"tool":"overview"}` → JSON with `ok: true`; `ssh … walldeck-outpost@localhost 'id'` → still answers the outpost's JSON (the forced command wins), never runs `id`; `{"tool":"restart_unit","args":{"unit":"sshd"}}` → `refused.kind == "denied"`; `journalctl -t walldeck-outpost -n 5` shows the three requests. Then `--outpost-remove` and confirm the user and sudoers file are gone.
- [ ] **Step 5: Commit**: `git commit -m "install.sh --outpost: set a machine up for the caretaker"`

---

## After this plan

The owner can set outposts up on each machine and query them from the Pi by hand. Nothing calls them on its own yet. Next plans: 2) model service and chat (read-only tools), 3) caretaker loop, records and recaps (with `fixes = false` first), 4) `install.sh --caretaker` on the Pi.
