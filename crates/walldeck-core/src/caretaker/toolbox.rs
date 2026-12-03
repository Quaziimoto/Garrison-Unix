// SPDX-License-Identifier: GPL-3.0-or-later
//! The caretaker's tools: walldeck's own state and read-only outpost requests.
//!
//! Read-only: the four fix tools are never offered to the model, and a call to
//! one by name is refused here before anything is sent.
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::config::{Config, Host};
use crate::hub::Hub;
use crate::outpost::client;
use crate::outpost::protocol::{Request, Response, parse_request};
use crate::remote::RunError;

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

/// The outpost tools that change things; refused by name.
const FIX_TOOLS: [&str; 4] = [
    "restart_unit",
    "vacuum_journal",
    "clean_package_cache",
    "start_job",
];

/// Walldeck's own summary of every machine and its active errors.
const STATUS_TOOL: &str = "homelab_status";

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

/// OpenAI function-tool schemas for the read-only tools. Outpost tools are
/// offered only when some host has an outpost.
pub fn schemas(cfg: &Config) -> Vec<Value> {
    let mut out = vec![tool(
        STATUS_TOOL,
        "Walldeck's view of every machine's status and its active errors.",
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
    out
}

/// What one tool call gave back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutcome {
    /// The machine asked, when the call got that far.
    pub host: Option<String>,
    /// Already capped; this goes back to the model.
    pub text: String,
}

impl ToolOutcome {
    fn new(host: Option<String>, text: String) -> ToolOutcome {
        ToolOutcome {
            host,
            text: cap(text),
        }
    }
}

/// Runs the model's tool calls. Failures come back as text for the model.
pub trait Toolbox: Sync {
    fn call(&self, name: &str, arguments: &str) -> impl Future<Output = ToolOutcome> + Send;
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

/// The toolbox over walldeck's hub and the machines' outposts.
pub struct HubToolbox {
    hub: Arc<Hub>,
    caller: Arc<dyn OutpostCaller>,
}

impl HubToolbox {
    pub fn new(hub: Arc<Hub>) -> HubToolbox {
        HubToolbox::with_caller(hub, Arc::new(SshCaller))
    }

    pub fn with_caller(hub: Arc<Hub>, caller: Arc<dyn OutpostCaller>) -> HubToolbox {
        HubToolbox { hub, caller }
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

    async fn outpost(&self, name: &str, arguments: &str) -> ToolOutcome {
        let outcome =
            |host: Option<&str>, text: String| ToolOutcome::new(host.map(String::from), text);
        let Ok(Value::Object(mut args)) = serde_json::from_str::<Value>(arguments) else {
            return outcome(None, "arguments must be a JSON object".into());
        };
        let cfg = self.hub.config();
        let wanted = match args.remove("host") {
            Some(Value::String(h)) => h,
            Some(other) => other.to_string(),
            None => String::new(),
        };
        let Some(host) = cfg.hosts.iter().find(|h| h.outpost && h.name == wanted) else {
            let hosts = outpost_hosts(&cfg);
            let hosts = if hosts.is_empty() {
                "none".to_string()
            } else {
                hosts.join(", ")
            };
            return outcome(
                None,
                format!("no host named \"{wanted}\" with an outpost; hosts: {hosts}"),
            );
        };
        let h = Some(host.name.as_str());
        let mut body = Map::new();
        body.insert("tool".into(), json!(name));
        if !args.is_empty() {
            body.insert("args".into(), Value::Object(args));
        }
        let bytes = Value::Object(body).to_string();
        let req = match parse_request(bytes.as_bytes()) {
            Ok(r) => r,
            Err(r) => return outcome(h, format!("bad arguments: {r}")),
        };
        if req.is_fix() {
            return outcome(h, fix_refusal(req.name()));
        }
        let text = match self.caller.call(host, &cfg, &req).await {
            Err(e) => format!("could not reach {}: {e}", host.name),
            Ok(resp) if resp.ok => resp.data.unwrap_or(Value::Null).to_string(),
            Ok(Response {
                refused: Some(r), ..
            }) => format!("refused: {r}"),
            Ok(resp) => format!(
                "error: {}",
                resp.error
                    .as_deref()
                    .unwrap_or("the outpost gave no reason")
            ),
        };
        outcome(h, text)
    }
}

fn fix_refusal(name: &str) -> String {
    format!("\"{name}\" changes things and is not available yet")
}

impl Toolbox for HubToolbox {
    async fn call(&self, name: &str, arguments: &str) -> ToolOutcome {
        if name == STATUS_TOOL {
            return ToolOutcome::new(None, self.status());
        }
        if FIX_TOOLS.contains(&name) {
            return ToolOutcome::new(None, fix_refusal(name));
        }
        if !READ_TOOLS.contains(&name) {
            let cfg = self.hub.config();
            let names: Vec<String> = schemas(&cfg)
                .iter()
                .filter_map(|t| t["function"]["name"].as_str().map(String::from))
                .collect();
            return ToolOutcome::new(
                None,
                format!("unknown tool \"{name}\"; use one of: {}", names.join(", ")),
            );
        }
        self.outpost(name, arguments).await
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
                format!("\"{fix}\" changes things and is not available yet")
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

    #[test]
    fn cap_cuts_on_char_boundary() {
        let long = "é".repeat(5000);
        assert_eq!(cap(long), format!("{}…(cut)", "é".repeat(4000)));
        assert_eq!(cap("short".into()), "short");
        let exact = "é".repeat(TOOL_RESULT_CHARS);
        assert_eq!(cap(exact.clone()), exact);
    }
}
