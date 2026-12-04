// SPDX-License-Identifier: GPL-3.0-or-later
//! The demo's model: no network, no weights. It follows a fixed script so the whole loop
//! (incident, investigation, fix and check, wall panel, chat) can be seen and tested with
//! `serve --demo`.
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::caretaker::investigate::CONCLUDE;
use crate::caretaker::model::{Message, Model, ModelError, Role, ToolCall, Turn};
use crate::hub::Hub;

/// What the demo's incidents recommend: nothing was checked on a real machine.
pub const DEMO_RECOMMENDATION: &str = "This is demo mode; nothing was checked on a real machine.";

/// What the demo's fixed incidents say: the fix was made on a canned outpost.
pub const DEMO_FIXED: &str = "This is demo mode; nothing was changed on a real machine.";

const STATUS_TOOL: &str = "homelab_status";
const RESTART_TOOL: &str = "restart_unit";
const BRIEF_START: &str = "Incident on ";
const BRIEF_MIDDLE: &str = ". What Garrix noticed:";

/// A model that plays the same few turns every time.
pub struct ScriptedModel {
    /// The hosts that have an outpost, as the config was when the model was made.
    outposts: Vec<String>,
}

impl ScriptedModel {
    pub fn new(hub: &Hub) -> ScriptedModel {
        let cfg = hub.config();
        ScriptedModel {
            outposts: cfg
                .hosts
                .iter()
                .filter(|h| h.outpost)
                .map(|h| h.name.clone())
                .collect(),
        }
    }
}

/// The script's call ids are `demo-` and the tool's name.
fn call_id(name: &str) -> String {
    format!("demo-{name}")
}

fn call(name: &str, args: Value) -> Turn {
    Turn {
        content: String::new(),
        tool_calls: vec![ToolCall {
            id: call_id(name),
            name: name.into(),
            arguments: args.to_string(),
        }],
    }
}

/// The host and the first trigger line, from the incident brief.
fn brief(messages: &[Message]) -> Option<(String, String)> {
    let text = messages
        .iter()
        .find(|m| m.role == Role::User && m.content.starts_with(BRIEF_START))?
        .content
        .as_str();
    let rest = text.strip_prefix(BRIEF_START)?;
    let (host, rest) = rest.split_once(BRIEF_MIDDLE)?;
    let first = rest
        .lines()
        .find_map(|l| l.strip_prefix("- "))
        .unwrap_or("something changed");
    Some((host.to_string(), first.to_string()))
}

/// The result text of the script's call to `name`, if it made one.
fn result_text<'a>(messages: &'a [Message], name: &str) -> Option<&'a str> {
    let id = call_id(name);
    messages
        .iter()
        .find(|m| m.role == Role::Tool && m.tool_call_id.as_deref() == Some(id.as_str()))
        .map(|m| m.content.as_str())
}

/// The result of the script's call to `name`, as JSON; none for a refusal or error text.
fn result_of(messages: &[Message], name: &str) -> Option<Value> {
    serde_json::from_str(result_text(messages, name)?).ok()
}

/// A failed unit from `overview` that the incident brief names.
fn failed_in_brief(messages: &[Message]) -> Option<String> {
    let text = &messages
        .iter()
        .find(|m| m.role == Role::User && m.content.starts_with(BRIEF_START))?
        .content;
    result_of(messages, "overview")?["failed_units"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .find(|u| text.contains(u))
        .map(String::from)
}

/// How many hosts Garrix lists and how many of them are not ok, from `homelab_status`.
fn host_counts(messages: &[Message]) -> (usize, usize) {
    let hosts = messages
        .iter()
        .rev()
        .filter(|m| m.role == Role::Tool)
        .find_map(|m| serde_json::from_str::<Value>(&m.content).ok())
        .and_then(|v| v["hosts"].as_array().cloned())
        .unwrap_or_default();
    let bad = hosts.iter().filter(|h| h["status"] != "ok").count();
    (hosts.len(), bad)
}

/// The text cut in three pieces on word boundaries, to stream.
fn three_chunks(text: &str) -> Vec<String> {
    let words: Vec<&str> = text.split_inclusive(' ').collect();
    let per = words.len().div_ceil(3).max(1);
    words.chunks(per).map(|w| w.concat()).collect()
}

impl Model for ScriptedModel {
    async fn turn(
        &self,
        messages: &[Message],
        tools: &[Value],
        _deadline: Instant,
        on_text: &mut (dyn FnMut(&str) + Send),
    ) -> Result<Turn, ModelError> {
        let offered = |name: &str| tools.iter().any(|t| t["function"]["name"] == name);
        let done = messages.iter().filter(|m| m.role == Role::Tool).count();
        if offered(CONCLUDE) {
            let (host, first) = brief(messages).unwrap_or_default();
            let overview = done == 1 && offered("overview") && self.outposts.contains(&host);
            // tried once at most: a refused restart is not tried again
            let tried = result_text(messages, RESTART_TOOL).is_some();
            let restarted = result_of(messages, RESTART_TOOL).is_some_and(|r| r["done"] == true);
            let failed = failed_in_brief(messages);
            return Ok(match (done, failed) {
                (0, ..) if offered(STATUS_TOOL) => call(STATUS_TOOL, json!({})),
                _ if overview => call("overview", json!({ "host": host })),
                (_, Some(unit)) if restarted => call(
                    CONCLUDE,
                    json!({
                        "outcome": "fixed",
                        "diagnosis": format!("Demo: {unit} had failed on {host}; restarted it"),
                        "recommendation": DEMO_FIXED,
                    }),
                ),
                (_, Some(unit)) if !tried && offered(RESTART_TOOL) => {
                    call(RESTART_TOOL, json!({ "host": host, "unit": unit }))
                }
                _ => call(
                    CONCLUDE,
                    json!({
                        "outcome": "recommend",
                        "diagnosis": format!("Demo: {first}"),
                        "recommendation": DEMO_RECOMMENDATION,
                    }),
                ),
            });
        }
        if done == 0 && offered(STATUS_TOOL) {
            return Ok(call(STATUS_TOOL, json!({})));
        }
        let (n, k) = host_counts(messages);
        let text = format!(
            "Demo mode: Garrix sees {n} hosts, {k} not ok. Ask the real model on the Pi for more."
        );
        for piece in three_chunks(&text) {
            on_text(&piece);
        }
        Ok(Turn {
            content: text,
            tool_calls: Vec::new(),
        })
    }
}

/// The model Garrix uses: the real one, or the script in demo mode.
pub enum AnyModel {
    Llama(crate::caretaker::model::LlamaModel),
    Scripted(ScriptedModel),
}

impl Model for AnyModel {
    async fn turn(
        &self,
        messages: &[Message],
        tools: &[Value],
        deadline: Instant,
        on_text: &mut (dyn FnMut(&str) + Send),
    ) -> Result<Turn, ModelError> {
        match self {
            AnyModel::Llama(m) => m.turn(messages, tools, deadline, on_text).await,
            AnyModel::Scripted(m) => m.turn(messages, tools, deadline, on_text).await,
        }
    }
}

/// The one place that picks the model, from the config as it is now.
pub fn model_for(hub: &Hub) -> AnyModel {
    if hub.snapshot().demo {
        AnyModel::Scripted(ScriptedModel::new(hub))
    } else {
        AnyModel::Llama(crate::caretaker::model::LlamaModel::new(
            &hub.config().caretaker.model_url,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caretaker::agent::{ChatEvent, Limits, run_chat};
    use crate::caretaker::investigate::investigate;
    use crate::caretaker::records::Outcome;
    use crate::caretaker::runner::HubGate;
    use crate::caretaker::toolbox::{HubToolbox, ToolOutcome, Toolbox, schemas};
    use crate::config::Config;
    use crate::demo::{self, Scenario};
    use std::sync::{Arc, Mutex};
    use tokio::sync::mpsc;

    fn demo_hub() -> Arc<Hub> {
        let hub = Hub::new(demo::config(Config::default(), Scenario::Mixed), true);
        demo::tick(&hub, Scenario::Mixed, 0.0);
        demo::tick(&hub, Scenario::Mixed, 2.0);
        hub
    }

    /// Passes calls on and remembers their names; refuses every restart when `.2`.
    struct Recorder(HubToolbox, Mutex<Vec<String>>, bool);

    impl Toolbox for Recorder {
        async fn call(&self, name: &str, arguments: &str) -> ToolOutcome {
            self.1.lock().unwrap().push(name.to_string());
            if self.2 && name == RESTART_TOOL {
                return ToolOutcome {
                    host: None,
                    ok: false,
                    text: "refused: already fixed 3 times in 24 h; this needs the owner".into(),
                };
            }
            self.0.call(name, arguments).await
        }

        fn fixes_on(&self) -> bool {
            self.0.fixes_on()
        }
    }

    fn brief_for(host: &str) -> String {
        format!(
            "Incident on {host}. What Garrix noticed:\n- error on {host} from nginx.service: upstream timed out\n- {host} is warn: disk 88%\nNow: {host} is warn: disk"
        )
    }

    async fn investigate_on(
        hub: &Arc<Hub>,
        host: &str,
    ) -> (crate::caretaker::investigate::Conclusion, Vec<String>) {
        investigate_brief(hub, brief_for(host), false).await
    }

    async fn investigate_brief(
        hub: &Arc<Hub>,
        brief: String,
        refuse_restarts: bool,
    ) -> (crate::caretaker::investigate::Conclusion, Vec<String>) {
        let model = model_for(hub);
        let tools = Recorder(
            HubToolbox::for_hub(hub.clone()),
            Mutex::new(Vec::new()),
            refuse_restarts,
        );
        let c = investigate(
            &model,
            &tools,
            &HubGate(hub.clone()),
            &schemas(&hub.config()),
            "system".into(),
            brief,
            8,
            5,
        )
        .await;
        let calls = tools.1.lock().unwrap().clone();
        (c, calls)
    }

    #[tokio::test]
    async fn scripted_incident_concludes() {
        let hub = demo_hub();
        let (c, calls) = investigate_on(&hub, "rhel-server").await;
        assert_eq!(c.outcome, Outcome::Recommend);
        assert_eq!(
            c.diagnosis,
            "Demo: error on rhel-server from nginx.service: upstream timed out"
        );
        assert_eq!(c.recommendation.as_deref(), Some(DEMO_RECOMMENDATION));
        assert_eq!(calls, ["homelab_status", "overview"]);
    }

    #[tokio::test]
    async fn scripted_incident_restarts_the_failed_unit_it_was_told_of() {
        let hub = demo_hub();
        let brief = format!(
            "{}\n- error from php-fpm.service: child exited on signal 11",
            brief_for("rhel-server")
        );
        let (c, calls) = investigate_brief(&hub, brief.clone(), false).await;
        assert_eq!(c.outcome, Outcome::Fixed);
        assert_eq!(
            c.diagnosis,
            "Demo: php-fpm.service had failed on rhel-server; restarted it"
        );
        assert_eq!(c.recommendation.as_deref(), Some(DEMO_FIXED));
        assert_eq!(calls, ["homelab_status", "overview", "restart_unit"]);
        // with fixes off, the same brief gets a suggestion
        let mut cfg = (*hub.config()).clone();
        cfg.caretaker.fixes = false;
        let off = Hub::new(cfg, true);
        let (c, calls) = investigate_brief(&off, brief.clone(), false).await;
        assert_eq!(c.outcome, Outcome::Recommend);
        assert_eq!(calls, ["homelab_status", "overview"]);
        // a refused restart is not tried again: a suggestion
        let (c, calls) = investigate_brief(&demo_hub(), brief, true).await;
        assert_eq!(c.outcome, Outcome::Recommend);
        assert_eq!(calls, ["homelab_status", "overview", "restart_unit"]);
    }

    #[tokio::test]
    async fn scripted_incident_skips_overview_without_an_outpost() {
        let hub = demo_hub();
        let (c, calls) = investigate_on(&hub, "media-box").await;
        assert_eq!(c.outcome, Outcome::Recommend);
        assert_eq!(calls, ["homelab_status"]);
    }

    #[tokio::test]
    async fn scripted_chat_answers() {
        let hub = demo_hub();
        let snap = hub.snapshot();
        let bad = snap
            .hosts
            .iter()
            .filter(|h| h.status != crate::state::Status::Ok)
            .count();
        let cfg = hub.config();
        let (tx, mut rx) = mpsc::channel(64);
        run_chat(
            &model_for(&hub),
            &HubToolbox::for_hub(hub.clone()),
            &schemas(&cfg),
            "system".into(),
            vec![Message::user("how are things?")],
            Limits::from_config(&cfg.caretaker),
            &tx,
        )
        .await;
        drop(tx);
        let mut events = Vec::new();
        while let Some(e) = rx.recv().await {
            events.push(e);
        }
        assert!(matches!(&events[0], ChatEvent::Tool { tool, .. } if tool == "homelab_status"));
        let text: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                ChatEvent::Text(t) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text.len(), 3, "{events:?}");
        assert_eq!(
            text.concat(),
            format!(
                "Demo mode: Garrix sees {} hosts, {bad} not ok. Ask the real model on the Pi for more.",
                snap.hosts.len()
            )
        );
        assert_eq!(events.last(), Some(&ChatEvent::Done));
    }
}
