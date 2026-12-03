// SPDX-License-Identifier: GPL-3.0-or-later
//! The demo's model: no network, no weights. It follows a fixed script so the whole loop
//! (incident, investigation, wall panel, chat) can be seen and tested with `serve --demo`.
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::caretaker::investigate::CONCLUDE;
use crate::caretaker::model::{Message, Model, ModelError, Role, ToolCall, Turn};
use crate::hub::Hub;

/// What the demo's incidents recommend: nothing was checked on a real machine.
pub const DEMO_RECOMMENDATION: &str = "This is demo mode; nothing was checked on a real machine.";

const STATUS_TOOL: &str = "homelab_status";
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

fn call(name: &str, args: Value) -> Turn {
    Turn {
        content: String::new(),
        tool_calls: vec![ToolCall {
            id: format!("demo-{name}"),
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
            return Ok(match done {
                0 if offered(STATUS_TOOL) => call(STATUS_TOOL, json!({})),
                _ if overview => call("overview", json!({ "host": host })),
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

    /// Passes calls on and remembers their names.
    struct Recorder(HubToolbox, Mutex<Vec<String>>);

    impl Toolbox for Recorder {
        async fn call(&self, name: &str, arguments: &str) -> ToolOutcome {
            self.1.lock().unwrap().push(name.to_string());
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
        let model = model_for(hub);
        let tools = Recorder(HubToolbox::for_hub(hub.clone()), Mutex::new(Vec::new()));
        let c = investigate(
            &model,
            &tools,
            &HubGate(hub.clone()),
            &schemas(&hub.config()),
            "system".into(),
            brief_for(host),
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
