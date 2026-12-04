// SPDX-License-Identifier: GPL-3.0-or-later
//! The caretaker's tools: Garrix's own state, read-only outpost requests and, when
//! `[caretaker] fixes` is on, the four fix tools.
//!
//! With fixes off, no fix tool is offered to the model and a call to one by name is
//! refused here before anything is sent. With fixes on, Garrix still refuses a
//! `start_job` for a unit that is not a check-in's job on that machine, and a
//! background fix repeated too often (the repeat guard).
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::caretaker::records::{ActionMode, NewAction, SENT_THEN_CANCELLED};
use crate::config::{Config, Host};
use crate::hub::Hub;
use crate::outpost::client;
use crate::outpost::protocol::{Request, Response, parse_request, unit_name};
use crate::remote::RunError;
use crate::state::now_unix;

/// Most characters of one tool result sent back to the model.
pub const TOOL_RESULT_CHARS: usize = 4000;

/// The outpost tools the model may call.
pub const READ_TOOLS: [&str; 6] = [
    "overview",
    "unit_status",
    "logs",
    "top_processes",
    "disk_usage",
    "cleanup_estimate",
];

/// The outpost tools that change things. Offered, and run, only when fixes are on.
pub const FIX_TOOLS: [&str; 4] = [
    "restart_unit",
    "vacuum_journal",
    "clean_package_cache",
    "start_job",
];

/// Successful background fixes of one kind (tool, host and unit) allowed in
/// [`REPEAT_WINDOW_SECS`]; the next is refused.
pub const REPEAT_LIMIT: u32 = 3;

/// The repeat guard's window: 24 hours.
pub const REPEAT_WINDOW_SECS: u64 = 86_400;

/// Why a fix is refused while `[caretaker] fixes` is off.
const FIXES_OFF: &str = "fixes are turned off";

/// Why the repeat guard refuses a fix: `already fixed 3 times in 24 h; this needs the
/// owner`.
pub fn repeated() -> String {
    format!(
        "already fixed {REPEAT_LIMIT} times in {} h; this needs the owner",
        REPEAT_WINDOW_SECS / 3600
    )
}

/// The result the repeat guard leaves on a fix it refused.
pub fn repeat_refusal() -> String {
    format!("refused: {}", repeated())
}

/// Whether `name` is one of the four fix tools.
pub fn is_fix_tool(name: &str) -> bool {
    FIX_TOOLS.contains(&name)
}

/// Garrix's own summary of every machine and its active errors.
pub(crate) const STATUS_TOOL: &str = "homelab_status";

/// Whether `name` is a tool that really runs (not refused, not unknown).
pub fn is_read_tool(name: &str) -> bool {
    name == STATUS_TOOL || READ_TOOLS.contains(&name)
}

/// How many active error groups `homelab_status` lists.
const STATUS_ERRORS: usize = 20;

/// Most characters of one error message in `homelab_status`.
const STATUS_MESSAGE_CHARS: usize = 200;

/// Most characters of a host's reason when `homelab_status` is still too long.
const STATUS_SHORT_REASON_CHARS: usize = 80;

/// Marks a result that was cut short.
pub const CUT_MARK: &str = "…(cut)";

/// Keep at most [`TOOL_RESULT_CHARS`] characters, marking a cut with `…(cut)`.
pub fn cap(s: String) -> String {
    cap_to(s, TOOL_RESULT_CHARS)
}

/// Keep at most `n` characters, marking a cut with `…(cut)`.
pub fn cap_to(s: String, n: usize) -> String {
    match s.char_indices().nth(n) {
        None => s,
        Some((at, _)) => {
            let mut s = s;
            s.truncate(at);
            s.push_str(CUT_MARK);
            s
        }
    }
}

fn first_chars(s: &str, n: usize) -> &str {
    match s.char_indices().nth(n) {
        None => s,
        Some((at, _)) => &s[..at],
    }
}

pub(crate) fn outpost_hosts(cfg: &Config) -> Vec<&str> {
    cfg.hosts
        .iter()
        .filter(|h| h.outpost)
        .map(|h| h.name.as_str())
        .collect()
}

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    let mut parameters = json!({"type": "object", "properties": properties});
    // some llama.cpp grammar builders reject an empty "required" list
    if !required.is_empty() {
        parameters["required"] = json!(required);
    }
    json!({
        "type": "function",
        "function": {
            "name": name,
            "description": description,
            "parameters": parameters,
        },
    })
}

/// OpenAI function-tool schemas. Outpost tools are offered only when some host has an
/// outpost; the fix tools only when, in addition, `[caretaker] fixes` is on.
pub fn schemas(cfg: &Config) -> Vec<Value> {
    let mut out = vec![tool(
        STATUS_TOOL,
        "Garrix's view of every machine's status and its active errors.",
        json!({}),
        &[],
    )];
    let hosts = outpost_hosts(cfg);
    if hosts.is_empty() {
        return out;
    }
    let host = json!({"type": "string", "enum": hosts, "description": "The machine to ask."});
    let unit =
        json!({"type": "string", "description": "A systemd unit, e.g. nginx or backup.timer."});
    for name in READ_TOOLS {
        let mut props = Map::new();
        props.insert("host".into(), host.clone());
        let mut required = vec!["host"];
        let description = match name {
            "overview" => "Uptime, load, memory, disks and failed units of one machine.",
            "unit_status" => {
                props.insert("unit".into(), unit.clone());
                required.push("unit");
                "The state, restart count and last result of one systemd unit."
            }
            "logs" => {
                props.insert("unit".into(), unit.clone());
                props.insert(
                    "priority".into(),
                    json!({"type": "string", "enum": ["err", "warning", "notice", "info"]}),
                );
                props.insert(
                    "since_minutes".into(),
                    json!({"type": "integer", "minimum": 1, "maximum": 1440}),
                );
                "Recent journal lines, optionally for one unit and priority."
            }
            "top_processes" => "The processes using the most CPU and memory.",
            "disk_usage" => {
                props.insert(
                    "mount".into(),
                    json!({"type": "string", "description": "An absolute mount point, e.g. /var."}),
                );
                required.push("mount");
                "The biggest directories under one mount point."
            }
            _ => "How much space the journal and package caches could free.",
        };
        out.push(tool(name, description, Value::Object(props), &required));
    }
    if !cfg.caretaker.fixes {
        return out;
    }
    for name in FIX_TOOLS {
        let mut props = Map::new();
        props.insert("host".into(), host.clone());
        let mut required = vec!["host"];
        let description = match name {
            "restart_unit" => {
                props.insert("unit".into(), unit.clone());
                required.push("unit");
                "Restart one systemd service that failed or hangs. Changes the machine."
            }
            "vacuum_journal" => {
                "Shrink the systemd journal to free disk space. Changes the machine."
            }
            "clean_package_cache" => {
                "Empty the package manager's cache to free disk space. Changes the machine."
            }
            _ => {
                props.insert(
                    "unit".into(),
                    json!({"type": "string", "description": "The unit of a check-in on that machine, e.g. backup."}),
                );
                required.push("unit");
                "Run a check-in's job now, e.g. a backup that missed its time. Changes the machine."
            }
        };
        out.push(tool(name, description, Value::Object(props), &required));
    }
    out
}

/// What one tool call gave back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutcome {
    /// The machine asked, when the call got that far.
    pub host: Option<String>,
    /// True only when the tool really ran and gave data; refusals, unknown
    /// tools, bad arguments and outpost failures are false.
    pub ok: bool,
    /// Already capped; this goes back to the model.
    pub text: String,
}

impl ToolOutcome {
    fn new(host: Option<String>, ok: bool, text: String) -> ToolOutcome {
        ToolOutcome {
            host,
            ok,
            text: cap(text),
        }
    }
}

/// Runs the model's tool calls. Failures come back as text for the model.
pub trait Toolbox: Sync {
    fn call(&self, name: &str, arguments: &str) -> impl Future<Output = ToolOutcome> + Send;

    /// Whether fixes are on right now, so the fix tools and the `fixed` outcome may be
    /// offered and accepted. Off unless a toolbox says otherwise.
    fn fixes_on(&self) -> bool {
        false
    }
}

/// Sends one request to a machine's outpost.
pub trait OutpostCaller: Send + Sync {
    fn call<'a>(
        &'a self,
        host: &'a Host,
        cfg: &'a Config,
        req: &'a Request,
    ) -> Pin<Box<dyn Future<Output = Result<Response, RunError>> + Send + 'a>>;
}

/// The real caller: ssh to the outpost.
struct SshCaller;

impl OutpostCaller for SshCaller {
    fn call<'a>(
        &'a self,
        host: &'a Host,
        cfg: &'a Config,
        req: &'a Request,
    ) -> Pin<Box<dyn Future<Output = Result<Response, RunError>> + Send + 'a>> {
        Box::pin(client::call(host, cfg, req))
    }
}

/// The demo's outposts: canned answers shaped like the real ones, so nothing is asked of a
/// real machine. Only [`DEMO_FAILED_UNIT`] is failed; a restart is remembered, so it
/// is active afterwards.
#[derive(Default)]
struct DemoCaller {
    /// The (host, unit) pairs restarted so far.
    restarted: std::sync::Mutex<Vec<(String, String)>>,
}

/// The demo's one failed unit.
const DEMO_FAILED_UNIT: &str = "php-fpm.service";

impl DemoCaller {
    fn was_restarted(&self, host: &str, unit: &str) -> bool {
        let r = self.restarted.lock().unwrap_or_else(|e| e.into_inner());
        r.iter().any(|(h, u)| h == host && u == unit)
    }

    fn answer(&self, host: &Host, req: &Request) -> Response {
        match req {
            Request::Overview => {
                let failed: Vec<&str> = [DEMO_FAILED_UNIT]
                    .into_iter()
                    .filter(|u| !self.was_restarted(&host.name, u))
                    .collect();
                Response::data(json!({
                    "uptime_secs": 86_400 * 5 + 4_321,
                    "load": [3.9, 3.4, 2.7],
                    "mem_total_kb": 16_384_000,
                    "mem_avail_kb": 1_310_720,
                    "swap_total_kb": 4_194_304,
                    "swap_free_kb": 1_048_576,
                    "disks": [
                        {"mount": "/", "used_kb": 440_000_000, "size_kb": 500_000_000, "used_pct": 88},
                    ],
                    "failed_units": failed,
                    "failed_units_error": null,
                }))
            }
            Request::UnitStatus { unit }
                if unit != DEMO_FAILED_UNIT || self.was_restarted(&host.name, unit) =>
            {
                Response::data(json!({
                    "Id": unit,
                    "LoadState": "loaded",
                    "ActiveState": "active",
                    "SubState": "running",
                    "Result": "success",
                    "NRestarts": "0",
                    "ExecMainStatus": "0",
                    "ActiveEnterTimestamp": "Wed 2026-12-02 09:45:03 UTC",
                    "InactiveEnterTimestamp": "Wed 2026-12-02 09:41:52 UTC",
                    "UnitFileState": "enabled",
                }))
            }
            Request::UnitStatus { unit } => Response::data(json!({
                "Id": unit,
                "LoadState": "loaded",
                "ActiveState": "failed",
                "SubState": "failed",
                "Result": "signal",
                "NRestarts": "6",
                "ExecMainStatus": "11",
                "ActiveEnterTimestamp": "Tue 2026-12-01 21:14:09 UTC",
                "InactiveEnterTimestamp": "Wed 2026-12-02 09:41:52 UTC",
                "UnitFileState": "enabled",
            })),
            Request::RestartUnit { unit } => {
                let was_failed = unit == DEMO_FAILED_UNIT && !self.was_restarted(&host.name, unit);
                if !self.was_restarted(&host.name, unit) {
                    let mut r = self.restarted.lock().unwrap_or_else(|e| e.into_inner());
                    r.push((host.name.clone(), unit.clone()));
                }
                Response::data(json!({
                    "done": true,
                    "exit": 0,
                    "timed_out": false,
                    "unit": unit,
                    "was_failed": was_failed,
                    "active_after": "active",
                }))
            }
            Request::Logs { unit, .. } => {
                let unit = unit.as_deref().unwrap_or("php-fpm");
                let name = &host.name;
                Response::data(json!({
                    "lines": [
                        format!("Dec 02 09:41:50 {name} {unit}[4102]: [pool www] child 4107 exited on signal 11 (SIGSEGV) after 3.2 seconds ×12"),
                        format!("Dec 02 09:41:52 {name} systemd[1]: {unit}.service: Failed with result 'signal'."),
                        format!("Dec 02 09:41:58 {name} systemd[1]: {unit}.service: Scheduled restart job, restart counter is at 6."),
                    ],
                    "truncated": false,
                }))
            }
            other => Response::error(format!(
                "demo mode has no canned answer for {}",
                other.name()
            )),
        }
    }
}

impl OutpostCaller for DemoCaller {
    fn call<'a>(
        &'a self,
        host: &'a Host,
        _cfg: &'a Config,
        req: &'a Request,
    ) -> Pin<Box<dyn Future<Output = Result<Response, RunError>> + Send + 'a>> {
        Box::pin(async move { Ok(self.answer(host, req)) })
    }
}

/// The toolbox over Garrix's hub and the machines' outposts.
pub struct HubToolbox {
    hub: Arc<Hub>,
    caller: Arc<dyn OutpostCaller>,
    /// When set, every call writes an action: the mode and the incident it belongs to.
    log: Option<(ActionMode, Option<i64>)>,
}

/// Text of the action left by a call that was dropped before it finished. A fix
/// dropped after it was sent leaves [`SENT_THEN_CANCELLED`] instead.
const CANCELLED: &str = "cancelled: the conversation ended or ran out of time";

/// How far a call got, for the action written if it is dropped.
#[derive(Default)]
struct Progress {
    /// The machine, once the call has found it.
    host: Option<String>,
    /// A fix request went to the outpost.
    sent_fix: bool,
}

/// Writes the call's action exactly once: on `finish`, or on drop if the
/// call future was cancelled first.
struct ActionGuard {
    hub: Arc<Hub>,
    mode: ActionMode,
    incident: Option<i64>,
    tool: String,
    args: String,
    progress: std::sync::Mutex<Progress>,
    done: bool,
}

impl ActionGuard {
    fn write(&self, host: Option<&str>, ok: bool, result: &str) {
        let action = NewAction {
            incident: self.incident,
            at: now_unix(),
            mode: self.mode,
            tool: &self.tool,
            host,
            args: &self.args,
            ok,
            result,
        };
        // short synchronous lock; a write error never fails the tool call
        if let Err(e) = self.hub.store_lenient().log_action(&action) {
            tracing::error!("could not record caretaker action {}: {e}", self.tool);
        }
    }

    fn finish(mut self, o: &ToolOutcome) {
        self.done = true;
        self.write(o.host.as_deref(), o.ok, &o.text);
    }
}

impl Drop for ActionGuard {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let (host, sent_fix) = {
            let p = self.progress.lock().unwrap_or_else(|e| e.into_inner());
            (p.host.clone(), p.sent_fix)
        };
        let result = if sent_fix {
            SENT_THEN_CANCELLED
        } else {
            CANCELLED
        };
        self.write(host.as_deref(), false, result);
    }
}

/// Most characters of a call's arguments kept in its action record.
const ARGS_LOG_CHARS: usize = 300;

impl HubToolbox {
    /// The toolbox for this hub: real outposts over ssh, canned ones in demo mode.
    pub fn for_hub(hub: Arc<Hub>) -> HubToolbox {
        let caller: Arc<dyn OutpostCaller> = if hub.snapshot().demo {
            Arc::new(DemoCaller::default())
        } else {
            Arc::new(SshCaller)
        };
        HubToolbox::with_caller(hub, caller)
    }

    pub fn with_caller(hub: Arc<Hub>, caller: Arc<dyn OutpostCaller>) -> HubToolbox {
        HubToolbox {
            hub,
            caller,
            log: None,
        }
    }

    /// Record every call as an action in `mode`, under `incident` if any.
    pub fn logging(mut self, mode: ActionMode, incident: Option<i64>) -> HubToolbox {
        self.log = Some((mode, incident));
        self
    }

    /// Hosts and the newest active errors as JSON that fits in one tool result.
    /// Errors come first; the oldest are dropped until it fits.
    fn status(&self) -> String {
        let snap = self.hub.snapshot();
        let mut hosts: Vec<Value> = snap
            .hosts
            .iter()
            .map(|h| {
                let mut o = json!({"name": h.name, "status": h.status});
                if let Some(r) = &h.reason {
                    o["reason"] = json!(r);
                }
                o
            })
            .collect();
        let mut errors: Vec<Value> = self
            .hub
            .groups(false, STATUS_ERRORS)
            .iter()
            .map(|g| {
                json!({
                    "host": g.host,
                    "source": g.source,
                    "level": g.level,
                    "message": first_chars(&g.message, STATUS_MESSAGE_CHARS),
                    "count": g.count,
                    "last_seen": g.last_seen,
                })
            })
            .collect();
        let total = snap.errors.active_count.max(errors.len() as u64);
        let render = |errors: &[Value], hosts: &[Value]| {
            // serde_json's map is sorted, so "errors…" keys come before "hosts"
            json!({
                "errors": errors,
                "errors_shown": errors.len(),
                "errors_total": total,
                "hosts": hosts,
            })
            .to_string()
        };
        let fits = |s: &str| s.chars().count() <= TOOL_RESULT_CHARS;
        loop {
            let text = render(&errors, &hosts);
            if fits(&text) || errors.is_empty() {
                break;
            }
            // newest first, so the last is the oldest
            errors.pop();
        }
        let text = render(&errors, &hosts);
        if fits(&text) {
            return text;
        }
        for h in &mut hosts {
            if let Some(r) = h["reason"].as_str() {
                h["reason"] = json!(first_chars(r, STATUS_SHORT_REASON_CHARS));
            }
        }
        // still too long: cap() cuts it, as for any other result
        render(&errors, &hosts)
    }

    async fn outpost(
        &self,
        cfg: &Config,
        name: &str,
        arguments: &str,
        progress: &std::sync::Mutex<Progress>,
    ) -> ToolOutcome {
        let outcome = |host: Option<&str>, ok: bool, text: String| {
            ToolOutcome::new(host.map(String::from), ok, text)
        };
        let Ok(Value::Object(mut args)) = serde_json::from_str::<Value>(arguments) else {
            return outcome(None, false, "arguments must be a JSON object".into());
        };
        let wanted = match args.remove("host") {
            Some(Value::String(h)) => h,
            Some(other) => other.to_string(),
            None => String::new(),
        };
        let Some(host) = cfg.hosts.iter().find(|h| h.outpost && h.name == wanted) else {
            let hosts = outpost_hosts(cfg);
            let hosts = if hosts.is_empty() {
                "none".to_string()
            } else {
                hosts.join(", ")
            };
            return outcome(
                None,
                false,
                format!("no host named \"{wanted}\" with an outpost; hosts: {hosts}"),
            );
        };
        let h = Some(host.name.as_str());
        if let Ok(mut p) = progress.lock() {
            p.host = Some(host.name.clone());
        }
        let mut body = Map::new();
        body.insert("tool".into(), json!(name));
        if !args.is_empty() {
            body.insert("args".into(), Value::Object(args));
        }
        let bytes = Value::Object(body).to_string();
        let req = match parse_request(bytes.as_bytes()) {
            Ok(r) => r,
            Err(r) => return outcome(h, false, format!("bad arguments: {r}")),
        };
        if req.is_fix()
            && let Some(why) = self.fix_refusal(cfg, host, &req)
        {
            return outcome(h, false, format!("refused: {why}"));
        }
        if req.is_fix() {
            // from here on, a dropped call may still have changed the machine
            progress.lock().unwrap_or_else(|e| e.into_inner()).sent_fix = true;
        }
        let (ok, text) = match self.caller.call(host, cfg, &req).await {
            Err(e) => (false, format!("could not reach {}: {e}", host.name)),
            Ok(resp) if resp.ok => (true, resp.data.unwrap_or(Value::Null).to_string()),
            Ok(Response {
                refused: Some(r), ..
            }) => (false, format!("refused: {r}")),
            Ok(resp) => (
                false,
                format!(
                    "error: {}",
                    resp.error
                        .as_deref()
                        .unwrap_or("the outpost gave no reason")
                ),
            ),
        };
        outcome(h, ok, text)
    }
}

impl HubToolbox {
    /// Why Garrix refuses this fix on `host`, after the switch was checked: a
    /// `start_job` for a unit that is not a check-in's job there, or a background fix
    /// already made [`REPEAT_LIMIT`] times in [`REPEAT_WINDOW_SECS`].
    fn fix_refusal(&self, cfg: &Config, host: &Host, req: &Request) -> Option<String> {
        let unit = match req {
            Request::RestartUnit { unit } | Request::StartJob { unit } => Some(unit.as_str()),
            _ => None,
        };
        if let (Request::StartJob { .. }, Some(unit)) = (req, unit) {
            let listed = cfg.checkins.iter().any(|c| {
                c.host.as_deref() == Some(host.name.as_str())
                    && c.unit.as_deref().and_then(|u| unit_name(u).ok()).as_deref() == Some(unit)
            });
            if !listed {
                return Some(format!(
                    "{unit} is not the job of a check-in on {}",
                    host.name
                ));
            }
        }
        if matches!(self.log, Some((ActionMode::Chat, _))) {
            // chat fixes are the owner's: neither counted nor refused by the guard
            return None;
        }
        let since = now_unix().saturating_sub(REPEAT_WINDOW_SECS);
        // a short synchronous lock, released before anything is sent
        let count = self
            .hub
            .store_lenient()
            .fix_count(&host.name, req.name(), unit, since);
        match count {
            Ok(n) if n >= REPEAT_LIMIT => Some(repeated()),
            Ok(_) => None,
            // when Garrix cannot tell, it does not fix
            Err(e) => Some(format!("could not check earlier fixes: {e}")),
        }
    }

    async fn run(
        &self,
        name: &str,
        arguments: &str,
        progress: &std::sync::Mutex<Progress>,
    ) -> ToolOutcome {
        if name == STATUS_TOOL {
            return ToolOutcome::new(None, true, self.status());
        }
        // read each call, so turning fixes off takes effect at once
        let cfg = self.hub.config();
        if is_fix_tool(name) && !cfg.caretaker.fixes {
            return ToolOutcome::new(None, false, format!("refused: {FIXES_OFF}"));
        }
        if !READ_TOOLS.contains(&name) && !is_fix_tool(name) {
            let names: Vec<String> = schemas(&cfg)
                .iter()
                .filter_map(|t| t["function"]["name"].as_str().map(String::from))
                .collect();
            return ToolOutcome::new(
                None,
                false,
                format!("unknown tool \"{name}\"; use one of: {}", names.join(", ")),
            );
        }
        self.outpost(&cfg, name, arguments, progress).await
    }
}

/// Valid JSON without its whitespace, so the args of a real call fit in the action
/// record whole and the repeat guard can read their unit back; anything else as given.
fn compact(arguments: &str) -> String {
    serde_json::from_str::<Value>(arguments)
        .map_or_else(|_| arguments.to_string(), |v| v.to_string())
}

impl Toolbox for HubToolbox {
    fn fixes_on(&self) -> bool {
        self.hub.config().caretaker.fixes
    }

    async fn call(&self, name: &str, arguments: &str) -> ToolOutcome {
        let guard = self.log.map(|(mode, incident)| ActionGuard {
            hub: self.hub.clone(),
            mode,
            incident,
            tool: name.to_string(),
            args: first_chars(&compact(arguments), ARGS_LOG_CHARS).to_string(),
            progress: std::sync::Mutex::new(Progress::default()),
            done: false,
        });
        let unlogged = std::sync::Mutex::new(Progress::default());
        let progress = guard.as_ref().map_or(&unlogged, |g| &g.progress);
        let outcome = self.run(name, arguments, progress).await;
        if let Some(g) = guard {
            g.finish(&outcome);
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::{Value, json};

    use super::*;
    use crate::errors::{ErrorEvent, Level};

    struct Fake {
        seen: Mutex<Vec<Request>>,
        fail: bool,
    }

    impl OutpostCaller for Fake {
        fn call<'a>(
            &'a self,
            _host: &'a Host,
            _cfg: &'a Config,
            req: &'a Request,
        ) -> Pin<Box<dyn Future<Output = Result<Response, RunError>> + Send + 'a>> {
            self.seen.lock().unwrap().push(req.clone());
            let fail = self.fail;
            Box::pin(async move {
                if fail {
                    Err(RunError::NoResponse("timed out".into()))
                } else {
                    Ok(Response::data(json!({"ok":1})))
                }
            })
        }
    }

    fn config() -> Config {
        toml::from_str("[[host]]\nname = \"rhel\"\noutpost = true\n\n[[host]]\nname = \"pi\"\n")
            .unwrap()
    }

    fn toolbox(fail: bool) -> (Arc<Hub>, Arc<Fake>, HubToolbox) {
        let hub = Hub::new(config(), true);
        let fake = Arc::new(Fake {
            seen: Mutex::new(Vec::new()),
            fail,
        });
        let tb = HubToolbox::with_caller(hub.clone(), fake.clone());
        (hub, fake, tb)
    }

    #[test]
    fn schemas_offer_only_read_tools_and_outpost_hosts() {
        let s = schemas(&config());
        let names: Vec<&str> = s
            .iter()
            .map(|t| t["function"]["name"].as_str().unwrap())
            .collect();
        let mut want = vec!["homelab_status"];
        want.extend(READ_TOOLS);
        assert_eq!(names, want);
        for n in &names {
            for bad in ["restart", "vacuum", "clean_package", "start_job"] {
                assert!(!n.contains(bad), "{n}");
            }
        }
        let overview = s
            .iter()
            .find(|t| t["function"]["name"] == "overview")
            .unwrap();
        assert_eq!(
            overview["function"]["parameters"]["properties"]["host"]["enum"],
            json!(["rhel"])
        );
        assert_eq!(schemas(&Config::default()).len(), 1);
        let status = &s[0]["function"]["parameters"];
        assert!(status.get("required").is_none());
        assert_eq!(
            overview["function"]["parameters"]["required"],
            json!(["host"])
        );
    }

    #[tokio::test]
    async fn homelab_status_lists_hosts_and_errors() {
        let (hub, _, tb) = toolbox(false);
        hub.record_error(&ErrorEvent {
            host: "rhel".into(),
            source: "nginx.service".into(),
            level: Level::Error,
            message: "x".repeat(500),
            at: crate::state::now_unix(),
        });
        let out = tb.call("homelab_status", "{}").await;
        assert_eq!(out.host, None);
        let v: Value = serde_json::from_str(&out.text).unwrap();
        assert_eq!(v["hosts"].as_array().unwrap().len(), 2);
        let errors = v["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 1);
        assert!(errors[0]["message"].as_str().unwrap().chars().count() <= 200);
        assert_eq!(errors[0]["host"], "rhel");
    }

    #[tokio::test]
    async fn homelab_status_stays_valid_json_when_long() {
        let (hub, _, tb) = toolbox(false);
        let now = crate::state::now_unix();
        for i in 0..30 {
            hub.record_error(&ErrorEvent {
                host: "rhel".into(),
                source: format!("svc{i}.service"),
                level: Level::Error,
                message: "x".repeat(200),
                at: now,
            });
        }
        let out = tb.call("homelab_status", "{}").await;
        assert!(out.text.chars().count() <= TOOL_RESULT_CHARS);
        let v: Value = serde_json::from_str(&out.text).unwrap();
        assert_eq!(v["hosts"].as_array().unwrap().len(), 2);
        let shown = v["errors_shown"].as_u64().unwrap();
        let total = v["errors_total"].as_u64().unwrap();
        assert_eq!(total, 30);
        assert!(shown < total);
        assert_eq!(v["errors"].as_array().unwrap().len() as u64, shown);
        assert!(out.text.find("\"errors\"").unwrap() < out.text.find("\"hosts\"").unwrap());
    }

    #[tokio::test]
    async fn outpost_read_goes_through_parse_request() {
        let (_, fake, tb) = toolbox(false);
        let out = tb
            .call(
                "logs",
                r#"{"host":"rhel","unit":"nginx","since_minutes":30}"#,
            )
            .await;
        assert_eq!(out.host.as_deref(), Some("rhel"));
        assert_eq!(out.text, r#"{"ok":1}"#);
        assert_eq!(
            *fake.seen.lock().unwrap(),
            vec![Request::Logs {
                unit: Some("nginx.service".into()),
                since_minutes: Some(30),
                priority: None,
            }]
        );
        let out = tb.call("overview", r#"{"host":"rhel"}"#).await;
        assert_eq!(out.text, r#"{"ok":1}"#);
        assert_eq!(fake.seen.lock().unwrap()[1], Request::Overview);
    }

    #[tokio::test]
    async fn bad_calls_become_error_text() {
        let (_, fake, tb) = toolbox(false);
        assert_eq!(
            tb.call("reboot", "{}").await.text,
            "unknown tool \"reboot\"; use one of: homelab_status, overview, unit_status, \
             logs, top_processes, disk_usage, cleanup_estimate"
        );
        for fix in [
            "restart_unit",
            "vacuum_journal",
            "clean_package_cache",
            "start_job",
        ] {
            assert_eq!(
                tb.call(fix, r#"{"host":"rhel","unit":"nginx"}"#).await.text,
                "refused: fixes are turned off"
            );
        }
        assert_eq!(
            tb.call("overview", "not json").await.text,
            "arguments must be a JSON object"
        );
        assert_eq!(
            tb.call("overview", r#"{"host":"pi"}"#).await.text,
            "no host named \"pi\" with an outpost; hosts: rhel"
        );
        let out = tb
            .call("unit_status", r#"{"host":"rhel","unit":"-x"}"#)
            .await;
        assert!(out.text.starts_with("bad arguments: "), "{}", out.text);
        assert!(fake.seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn unreachable_host_is_text() {
        let (_, _, tb) = toolbox(true);
        let out = tb.call("overview", r#"{"host":"rhel"}"#).await;
        assert!(
            out.text.starts_with("could not reach rhel: "),
            "{}",
            out.text
        );
        assert_eq!(out.host.as_deref(), Some("rhel"));
    }

    #[tokio::test]
    async fn logging_toolbox_writes_actions() {
        use crate::caretaker::records::ActionMode;
        let (hub, _, tb) = toolbox(false);
        let tb = tb.logging(ActionMode::Chat, None);
        let args = format!(r#"{{"host":"pi","pad":"{}"}}"#, "é".repeat(400));
        let out = tb.call("logs", r#"{"host":"rhel"}"#).await;
        assert!(out.ok);
        let out = tb.call("restart_unit", &args).await;
        assert!(!out.ok);
        let acts = hub.store().chat_actions(0, 10).unwrap();
        assert_eq!(acts.len(), 2);
        // newest first
        assert_eq!(acts[1].tool, "logs");
        assert_eq!(acts[1].host.as_deref(), Some("rhel"));
        assert!(acts[1].ok);
        assert_eq!(acts[1].mode, ActionMode::Chat);
        assert_eq!(acts[0].tool, "restart_unit");
        assert!(!acts[0].ok);
        assert_eq!(acts[0].host, None);
        assert_eq!(acts[0].result, out.text);
        assert_eq!(acts[0].args.chars().count(), 300);
        assert!(args.starts_with(&acts[0].args));
        // a plain toolbox writes nothing
        let (hub2, _, plain) = toolbox(false);
        plain.call("homelab_status", "{}").await;
        assert!(hub2.store().chat_actions(0, 10).unwrap().is_empty());
    }

    struct Hang;

    impl OutpostCaller for Hang {
        fn call<'a>(
            &'a self,
            _host: &'a Host,
            _cfg: &'a Config,
            _req: &'a Request,
        ) -> Pin<Box<dyn Future<Output = Result<Response, RunError>> + Send + 'a>> {
            Box::pin(async {
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                Ok(Response::data(json!({})))
            })
        }
    }

    #[tokio::test]
    async fn cancelled_call_is_logged() {
        let hub = Hub::new(config(), true);
        let tb =
            HubToolbox::with_caller(hub.clone(), Arc::new(Hang)).logging(ActionMode::Chat, None);
        let r = tokio::time::timeout(
            std::time::Duration::from_millis(200),
            tb.call("overview", r#"{"host":"rhel"}"#),
        )
        .await;
        assert!(r.is_err());
        let acts = hub.store().chat_actions(0, 10).unwrap();
        assert_eq!(acts.len(), 1, "{acts:?}");
        assert!(!acts[0].ok);
        assert_eq!(acts[0].tool, "overview");
        assert_eq!(acts[0].host.as_deref(), Some("rhel"));
        assert_eq!(acts[0].result, CANCELLED);
    }

    #[tokio::test]
    async fn fix_cancelled_after_it_was_sent_may_have_run() {
        let hub = Hub::new(toml::from_str(FIXES_ON).unwrap(), true);
        let tb =
            HubToolbox::with_caller(hub.clone(), Arc::new(Hang)).logging(ActionMode::Auto, Some(1));
        let r = tokio::time::timeout(
            std::time::Duration::from_millis(200),
            tb.call("restart_unit", r#"{"host":"rhel","unit":"nginx"}"#),
        )
        .await;
        assert!(r.is_err());
        let acts = hub.store().actions_for(1).unwrap();
        assert_eq!(acts.len(), 1, "{acts:?}");
        assert!(!acts[0].ok);
        assert_eq!(
            acts[0].result,
            "cancelled after it was sent; it may have run"
        );
    }

    #[tokio::test]
    async fn completed_call_logs_once() {
        let (hub, _, tb) = toolbox(false);
        let tb = tb.logging(ActionMode::Chat, None);
        tb.call("overview", r#"{"host":"rhel"}"#).await;
        let acts = hub.store().chat_actions(0, 10).unwrap();
        assert_eq!(acts.len(), 1, "{acts:?}");
        assert!(acts[0].ok);
    }

    #[tokio::test]
    async fn ok_is_true_only_for_data() {
        let (_, _, tb) = toolbox(false);
        assert!(tb.call("homelab_status", "{}").await.ok);
        assert!(tb.call("overview", r#"{"host":"rhel"}"#).await.ok);
        for (n, a) in [
            ("reboot", "{}"),
            ("overview", "nope"),
            ("overview", r#"{"host":"pi"}"#),
            ("unit_status", r#"{"host":"rhel","unit":"-x"}"#),
            ("", ""),
        ] {
            assert!(!tb.call(n, a).await.ok, "{n}");
        }
        let (_, _, down) = toolbox(true);
        assert!(!down.call("overview", r#"{"host":"rhel"}"#).await.ok);
    }

    const FIXES_ON: &str = "[caretaker]\nfixes = true\n\n[[host]]\nname = \"rhel\"\noutpost = true\n\n[[host]]\nname = \"pi\"\n\n[[checkin]]\nname = \"backup\"\nevery_hours = 24\nhost = \"rhel\"\nunit = \"backup\"\n\n[[checkin]]\nname = \"pi-backup\"\nevery_hours = 24\nhost = \"pi\"\nunit = \"sync\"\n";

    fn fix_toolbox(cfg: &str, mode: ActionMode) -> (Arc<Hub>, Arc<Fake>, HubToolbox) {
        let hub = Hub::new(toml::from_str(cfg).unwrap(), true);
        let fake = Arc::new(Fake {
            seen: Mutex::new(Vec::new()),
            fail: false,
        });
        let tb = HubToolbox::with_caller(hub.clone(), fake.clone()).logging(mode, Some(1));
        (hub, fake, tb)
    }

    fn names(s: &[Value]) -> Vec<&str> {
        s.iter()
            .map(|t| t["function"]["name"].as_str().unwrap())
            .collect()
    }

    #[test]
    fn schemas_offer_fixes_only_when_on() {
        let off = schemas(&config());
        for fix in FIX_TOOLS {
            assert!(!names(&off).contains(&fix), "{fix}");
            assert!(is_fix_tool(fix));
            assert!(!is_read_tool(fix));
        }
        assert!(!is_fix_tool("logs"));
        let on: Config = toml::from_str(FIXES_ON).unwrap();
        let s = schemas(&on);
        let n = names(&s);
        for fix in FIX_TOOLS {
            assert!(n.contains(&fix), "{fix}");
        }
        assert_eq!(n.len(), 1 + READ_TOOLS.len() + FIX_TOOLS.len());
        let params = |name: &str| {
            s.iter().find(|t| t["function"]["name"] == name).unwrap()["function"]["parameters"]
                .clone()
        };
        for (fix, required) in [
            ("restart_unit", json!(["host", "unit"])),
            ("start_job", json!(["host", "unit"])),
            ("vacuum_journal", json!(["host"])),
            ("clean_package_cache", json!(["host"])),
        ] {
            let p = params(fix);
            assert_eq!(p["required"], required, "{fix}");
            assert_eq!(p["properties"]["host"]["enum"], json!(["rhel"]), "{fix}");
        }
        // on, but no machine has an outpost: nothing to fix with
        let mut bare = on.clone();
        bare.hosts.iter_mut().for_each(|h| h.outpost = false);
        assert_eq!(names(&schemas(&bare)), vec!["homelab_status"]);
    }

    #[tokio::test]
    async fn fix_refused_when_off_sends_nothing() {
        let (hub, fake, tb) = fix_toolbox(
            &FIXES_ON.replace("fixes = true", "fixes = false"),
            ActionMode::Auto,
        );
        for fix in FIX_TOOLS {
            let out = tb.call(fix, r#"{"host":"rhel","unit":"backup"}"#).await;
            assert!(!out.ok);
            assert_eq!(out.text, "refused: fixes are turned off");
        }
        assert!(fake.seen.lock().unwrap().is_empty());
        // each refusal is an action, so the recap shows it
        let acts = hub.store().actions_for(1).unwrap();
        assert_eq!(acts.len(), 4);
        assert!(
            acts.iter()
                .all(|a| !a.ok && a.result == "refused: fixes are turned off")
        );
    }

    #[tokio::test]
    async fn fix_goes_through_when_on() {
        let (hub, fake, tb) = fix_toolbox(FIXES_ON, ActionMode::Auto);
        let out = tb
            .call("restart_unit", r#"{"host":"rhel","unit":"nginx"}"#)
            .await;
        assert!(out.ok, "{}", out.text);
        assert_eq!(
            *fake.seen.lock().unwrap(),
            vec![Request::RestartUnit {
                unit: "nginx.service".into()
            }]
        );
        let acts = hub.store().actions_for(1).unwrap();
        assert_eq!(acts.len(), 1);
        assert_eq!(acts[0].tool, "restart_unit");
        assert_eq!(acts[0].host.as_deref(), Some("rhel"));
        assert_eq!(acts[0].mode, ActionMode::Auto);
        assert!(acts[0].ok);
        for fix in ["vacuum_journal", "clean_package_cache"] {
            assert!(tb.call(fix, r#"{"host":"rhel"}"#).await.ok, "{fix}");
        }
        let out = tb
            .call("start_job", r#"{"host":"rhel","unit":"backup"}"#)
            .await;
        assert!(out.ok, "{}", out.text);
        assert_eq!(
            fake.seen.lock().unwrap()[3],
            Request::StartJob {
                unit: "backup.service".into()
            }
        );
    }

    #[tokio::test]
    async fn start_job_needs_a_checkin_on_that_host() {
        let cfg = FIXES_ON.replace("name = \"pi\"\n", "name = \"pi\"\noutpost = true\n");
        let (hub, fake, tb) = fix_toolbox(&cfg, ActionMode::Chat);
        for (host, unit) in [("rhel", "nginx"), ("rhel", "sync"), ("pi", "backup")] {
            let out = tb
                .call(
                    "start_job",
                    &json!({"host": host, "unit": unit}).to_string(),
                )
                .await;
            assert!(!out.ok, "{host} {unit}");
            assert_eq!(
                out.text,
                format!("refused: {unit}.service is not the job of a check-in on {host}")
            );
            assert_eq!(out.host.as_deref(), Some(host));
        }
        assert!(fake.seen.lock().unwrap().is_empty());
        assert_eq!(hub.store().actions_for(1).unwrap().len(), 3);
        assert!(
            tb.call("start_job", r#"{"host":"pi","unit":"sync.service"}"#)
                .await
                .ok
        );
    }

    #[tokio::test]
    async fn fourth_fix_in_a_day_is_refused() {
        let (hub, fake, tb) = fix_toolbox(FIXES_ON, ActionMode::Auto);
        let now = now_unix();
        let log = |at: u64| {
            hub.store()
                .log_action(&NewAction {
                    incident: Some(9),
                    at,
                    mode: ActionMode::Auto,
                    tool: "restart_unit",
                    host: Some("rhel"),
                    args: r#"{"host":"rhel","unit":"nginx"}"#,
                    ok: true,
                    result: "{}",
                })
                .unwrap()
        };
        let oldest = log(now - REPEAT_WINDOW_SECS + 600);
        log(now - 3600);
        log(now - 60);
        let nginx = r#"{"host":"rhel","unit":"nginx"}"#;
        let out = tb.call("restart_unit", nginx).await;
        assert!(!out.ok);
        assert_eq!(
            out.text,
            "refused: already fixed 3 times in 24 h; this needs the owner"
        );
        assert_eq!(out.host.as_deref(), Some("rhel"));
        assert!(fake.seen.lock().unwrap().is_empty());
        // another unit still goes
        assert!(
            tb.call("restart_unit", r#"{"host":"rhel","unit":"php-fpm"}"#)
                .await
                .ok
        );
        // a toolbox that logs nothing is not the owner's chat: the guard holds
        let unlogged = HubToolbox::with_caller(hub.clone(), fake.clone());
        assert_eq!(
            unlogged.call("restart_unit", nginx).await.text,
            repeat_refusal()
        );
        assert_eq!(fake.seen.lock().unwrap().len(), 1);
        // chat is neither counted nor refused
        let chat =
            HubToolbox::with_caller(hub.clone(), fake.clone()).logging(ActionMode::Chat, None);
        assert!(chat.call("restart_unit", nginx).await.ok);
        assert_eq!(fake.seen.lock().unwrap().len(), 2);
        // one of the three falls out of the window: it goes
        hub.store()
            .db
            .execute(
                "UPDATE actions SET at = ?1 WHERE id = ?2",
                rusqlite::params![(now - REPEAT_WINDOW_SECS - 1) as i64, oldest],
            )
            .unwrap();
        assert!(tb.call("restart_unit", nginx).await.ok);
        assert_eq!(fake.seen.lock().unwrap().len(), 3);
        assert_eq!(REPEAT_LIMIT, 3);
        assert_eq!(REPEAT_WINDOW_SECS, 86_400);
    }

    #[tokio::test]
    async fn padded_fix_args_still_count_for_the_guard() {
        let (hub, fake, tb) = fix_toolbox(FIXES_ON, ActionMode::Auto);
        let padded = format!(
            "{{\n{}\"host\": \"rhel\",\n{}\"unit\": \"nginx\"\n}}",
            " ".repeat(200),
            " ".repeat(200)
        );
        for _ in 0..3 {
            assert!(tb.call("restart_unit", &padded).await.ok);
        }
        let acts = hub.store().actions_for(1).unwrap();
        assert_eq!(acts[0].args, r#"{"host":"rhel","unit":"nginx"}"#);
        let out = tb.call("restart_unit", &padded).await;
        assert_eq!(
            out.text,
            "refused: already fixed 3 times in 24 h; this needs the owner"
        );
        assert_eq!(fake.seen.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn fixes_off_mid_incident_refuses_the_next_fix() {
        let (hub, fake, tb) = fix_toolbox(FIXES_ON, ActionMode::Auto);
        assert!(tb.call("vacuum_journal", r#"{"host":"rhel"}"#).await.ok);
        let mut cfg = (*hub.config()).clone();
        cfg.caretaker.fixes = false;
        hub.set_config(cfg);
        let out = tb.call("vacuum_journal", r#"{"host":"rhel"}"#).await;
        assert!(!out.ok);
        assert_eq!(out.text, "refused: fixes are turned off");
        assert_eq!(fake.seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn demo_caller_restarts_then_reports_active() {
        let cfg = config();
        let host = &cfg.hosts[0];
        let demo = DemoCaller::default();
        let unit = Request::UnitStatus {
            unit: "php-fpm.service".into(),
        };
        let ask = |req: Request| {
            let (demo, cfg) = (&demo, &cfg);
            async move { demo.call(host, cfg, &req).await.unwrap() }
        };
        let before = ask(unit.clone()).await.data.unwrap();
        assert_eq!(before["ActiveState"], "failed");
        // only the demo's failed unit is failed
        let nginx = Request::UnitStatus {
            unit: "nginx.service".into(),
        };
        assert_eq!(ask(nginx).await.data.unwrap()["ActiveState"], "active");
        let restart = ask(Request::RestartUnit {
            unit: "php-fpm.service".into(),
        })
        .await;
        assert!(restart.ok, "{restart:?}");
        assert_eq!(restart.data.as_ref().unwrap()["done"], true);
        let after = ask(unit).await.data.unwrap();
        assert_eq!(after["ActiveState"], "active");
        let overview = ask(Request::Overview).await.data.unwrap();
        assert_eq!(overview["failed_units"], json!([]));
        // another machine's unit was not restarted
        let other = Host {
            name: "elsewhere".into(),
            ..host.clone()
        };
        let req = Request::UnitStatus {
            unit: "php-fpm.service".into(),
        };
        let theirs = demo.call(&other, &cfg, &req).await.unwrap().data.unwrap();
        assert_eq!(theirs["ActiveState"], "failed");
    }

    #[test]
    fn cap_cuts_on_char_boundary() {
        let long = "é".repeat(5000);
        assert_eq!(cap(long), format!("{}…(cut)", "é".repeat(4000)));
        assert_eq!(cap("short".into()), "short");
        let exact = "é".repeat(TOOL_RESULT_CHARS);
        assert_eq!(cap(exact.clone()), exact);
    }
}
