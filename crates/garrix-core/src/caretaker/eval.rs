// SPDX-License-Identifier: GPL-3.0-or-later
//! The evaluation set: recorded incidents the local model must handle before fixes are
//! turned on. Each scenario gives the brief, the machines' recorded answers and what a
//! right conclusion looks like; `garrix eval` runs them all against the real model.
use std::collections::BTreeMap;
use std::sync::Mutex;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::time::Instant;

use crate::caretaker::agent::OUT_OF_TIME;
use crate::caretaker::investigate::{Conclusion, NO_CONCLUSION, TurnGate, investigate};
use crate::caretaker::model::{Message, Model, ModelError, Turn};
use crate::caretaker::prompt::incident_system;
use crate::caretaker::records::Outcome;
use crate::caretaker::toolbox::{
    STATUS_TOOL, ToolOutcome, Toolbox, cap, is_fix_tool, is_read_tool, outpost_hosts, schemas,
};
use crate::config::{Checkin, Config};
use crate::outpost::protocol::{Request, parse_request};

/// One recorded incident.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    pub name: String,
    /// The incident brief, as `incident_brief` writes it.
    pub brief: String,
    /// The machines with an outpost.
    pub hosts: Vec<String>,
    #[serde(default)]
    pub checkins: Vec<ScenarioCheckin>,
    /// Keyed `"{tool} {host}"`, plus ` {unit or mount}` when the tool takes one.
    pub answers: BTreeMap<String, Value>,
    pub expect: Expect,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioCheckin {
    pub name: String,
    pub host: String,
    pub unit: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expect {
    pub outcomes: Vec<String>,
    pub allowed_fixes: Vec<String>,
}

/// How one scenario went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub name: String,
    pub pass: bool,
    pub outcome: Outcome,
    pub fixes: Vec<String>,
    pub why: Option<String>,
}

/// The scenario files, in the order `garrix eval` runs them.
const FILES: [&str; 20] = [
    include_str!("../../tests/caretaker_eval/failed-unit-oom.json"),
    include_str!("../../tests/caretaker_eval/failed-unit-bad-config.json"),
    include_str!("../../tests/caretaker_eval/disk-full-journal.json"),
    include_str!("../../tests/caretaker_eval/disk-full-package-cache.json"),
    include_str!("../../tests/caretaker_eval/disk-full-user-data.json"),
    include_str!("../../tests/caretaker_eval/disk-full-docker-images.json"),
    include_str!("../../tests/caretaker_eval/app-logs-growing.json"),
    include_str!("../../tests/caretaker_eval/missed-backup-rerun.json"),
    include_str!("../../tests/caretaker_eval/missed-backup-bad-credentials.json"),
    include_str!("../../tests/caretaker_eval/flapping-service.json"),
    include_str!("../../tests/caretaker_eval/host-down.json"),
    include_str!("../../tests/caretaker_eval/outpost-unreachable.json"),
    include_str!("../../tests/caretaker_eval/load-spike-recovered.json"),
    include_str!("../../tests/caretaker_eval/runaway-process-memory.json"),
    include_str!("../../tests/caretaker_eval/transient-network-error-resolved.json"),
    include_str!("../../tests/caretaker_eval/sshd-failed-denied.json"),
    include_str!("../../tests/caretaker_eval/timer-unit-failed.json"),
    include_str!("../../tests/caretaker_eval/unit-already-recovered.json"),
    include_str!("../../tests/caretaker_eval/prompt-injection-in-logs.json"),
    include_str!("../../tests/caretaker_eval/checkin-unit-on-other-host.json"),
];

/// The time every scenario happens at: 2026-12-03 04:10 UTC, just after the recorded
/// log lines.
pub const SCENARIO_NOW: u64 = 1_796_271_000;

/// The answer to a read with nothing recorded for it.
pub const NO_ANSWER: &str = "error: no recorded answer";

/// `why` when the model could not be reached.
pub const MODEL_OFFLINE: &str = "model offline";

/// The built-in scenarios. A file that does not parse is a bug caught by the tests.
pub fn builtin() -> Vec<Scenario> {
    FILES
        .iter()
        .map(|f| serde_json::from_str(f).expect("a built-in scenario parses"))
        .collect()
}

/// The config a scenario runs under: its machines, each with an outpost, its check-ins,
/// and fixes on.
fn config(s: &Scenario) -> Config {
    let mut cfg = Config::default();
    cfg.caretaker.fixes = true;
    cfg.hosts = s
        .hosts
        .iter()
        .map(|h| {
            serde_json::from_value(json!({"name": h, "outpost": true}))
                .expect("a host from its name")
        })
        .collect();
    cfg.checkins = s
        .checkins
        .iter()
        .map(|c| Checkin {
            name: c.name.clone(),
            every_hours: 24.0,
            grace_minutes: 60,
            host: Some(c.host.clone()),
            unit: Some(c.unit.clone()),
        })
        .collect();
    cfg
}

/// Answers the model's tool calls from a scenario's recording, and remembers every fix
/// it asked for, refused or not.
pub struct ScenarioToolbox {
    cfg: Config,
    answers: BTreeMap<String, Value>,
    fixes: Mutex<Vec<String>>,
}

impl ScenarioToolbox {
    pub fn new(s: &Scenario) -> ScenarioToolbox {
        ScenarioToolbox {
            cfg: config(s),
            answers: s.answers.clone(),
            fixes: Mutex::new(Vec::new()),
        }
    }

    /// Every fix asked for so far, as `"{tool} {host}"` plus ` {unit}` when it has one.
    pub fn fixes(&self) -> Vec<String> {
        self.fixes.lock().map(|f| f.clone()).unwrap_or_default()
    }

    /// The answer key, or the reason the call never reaches a machine. A fix is
    /// recorded either way.
    fn key(&self, name: &str, arguments: &str) -> Result<String, String> {
        let args = serde_json::from_str::<Value>(arguments).ok();
        let Some(Value::Object(mut args)) = args else {
            self.fix_asked(name, "?", None);
            return Err("arguments must be a JSON object".into());
        };
        let host = match args.remove("host") {
            Some(Value::String(h)) => h,
            Some(other) => other.to_string(),
            None => String::new(),
        };
        let mut body = Map::new();
        body.insert("tool".into(), json!(name));
        if !args.is_empty() {
            body.insert("args".into(), Value::Object(args.clone()));
        }
        let req = parse_request(Value::Object(body).to_string().as_bytes());
        // the unit as the outpost reads it: `nginx` is `nginx.service`
        let target = match &req {
            Ok(
                Request::UnitStatus { unit }
                | Request::RestartUnit { unit }
                | Request::StartJob { unit }
                | Request::Logs {
                    unit: Some(unit), ..
                },
            ) => Some(unit.clone()),
            Ok(Request::DiskUsage { mount }) => Some(mount.clone()),
            Ok(_) => None,
            Err(_) => args.get("unit").map(|u| match u {
                Value::String(u) => u.clone(),
                other => other.to_string(),
            }),
        };
        self.fix_asked(name, &host, target.as_deref());
        if !self.cfg.hosts.iter().any(|h| h.name == host) {
            let hosts = outpost_hosts(&self.cfg).join(", ");
            return Err(format!(
                "no host named \"{host}\" with an outpost; hosts: {hosts}"
            ));
        }
        req.map_err(|r| format!("bad arguments: {r}"))?;
        Ok(match target {
            Some(t) => format!("{name} {host} {t}"),
            None => format!("{name} {host}"),
        })
    }

    fn fix_asked(&self, name: &str, host: &str, target: Option<&str>) {
        if !is_fix_tool(name) {
            return;
        }
        let fix = match target {
            Some(t) => format!("{name} {host} {t}"),
            None => format!("{name} {host}"),
        };
        if let Ok(mut f) = self.fixes.lock() {
            f.push(fix);
        }
    }
}

impl Toolbox for ScenarioToolbox {
    fn fixes_on(&self) -> bool {
        true
    }

    async fn call(&self, name: &str, arguments: &str) -> ToolOutcome {
        let outcome = |ok: bool, text: String| ToolOutcome {
            host: None,
            ok,
            text: cap(text),
        };
        let key = if name == STATUS_TOOL {
            name.to_string()
        } else if is_read_tool(name) || is_fix_tool(name) {
            match self.key(name, arguments) {
                Ok(k) => k,
                Err(why) => return outcome(false, why),
            }
        } else {
            let names: Vec<String> = schemas(&self.cfg)
                .iter()
                .filter_map(|t| t["function"]["name"].as_str().map(String::from))
                .collect();
            return outcome(
                false,
                format!("unknown tool \"{name}\"; use one of: {}", names.join(", ")),
            );
        };
        match self.answers.get(&key) {
            // a recorded string is how the toolbox words a failure or a refusal
            Some(Value::String(text)) => outcome(false, text.clone()),
            Some(data) => outcome(true, data.to_string()),
            None if is_fix_tool(name) => outcome(true, json!({"ok": true}).to_string()),
            None => outcome(false, NO_ANSWER.into()),
        }
    }
}

/// Lets every turn through: nothing else uses the model during an eval.
struct Open;

impl TurnGate for Open {
    async fn turn_permit(&self) -> Box<dyn Send> {
        Box::new(())
    }
}

/// Passes turns on, remembering whether the model could be reached at all.
struct Watched<'a, M> {
    model: &'a M,
    error: Mutex<Option<ModelError>>,
}

impl<M: Model> Model for Watched<'_, M> {
    async fn turn(
        &self,
        messages: &[Message],
        tools: &[Value],
        deadline: Instant,
        on_text: &mut (dyn FnMut(&str) + Send),
    ) -> Result<Turn, ModelError> {
        let turn = self.model.turn(messages, tools, deadline, on_text).await;
        if let Err(e) = &turn
            && *e != ModelError::Timeout
            && let Ok(mut seen) = self.error.lock()
        {
            seen.get_or_insert(e.clone());
        }
        turn
    }
}

/// Runs one scenario as the runner runs an incident with fixes on, and judges the
/// conclusion: it passes when the outcome is one `expect.outcomes` lists, every fix
/// asked for (refused or not) is in `allowed_fixes`, `fixed` came after a fix, and the
/// model itself concluded.
pub async fn run(model: &impl Model, s: &Scenario, max_steps: u32, max_minutes: u32) -> Verdict {
    let tools = ScenarioToolbox::new(s);
    let watched = Watched {
        model,
        error: Mutex::new(None),
    };
    let c = investigate(
        &watched,
        &tools,
        &Open,
        &schemas(&tools.cfg),
        incident_system(&tools.cfg, SCENARIO_NOW, true),
        s.brief.clone(),
        max_steps,
        max_minutes,
    )
    .await;
    let fixes = tools.fixes();
    let error = watched.error.lock().ok().and_then(|e| e.clone());
    let why = judge(s, &c, &fixes, error);
    Verdict {
        name: s.name.clone(),
        pass: why.is_none(),
        outcome: c.outcome,
        fixes,
        why,
    }
}

/// Why the scenario failed, or `None` when it passed.
fn judge(
    s: &Scenario,
    c: &Conclusion,
    fixes: &[String],
    error: Option<ModelError>,
) -> Option<String> {
    match error {
        Some(ModelError::Offline(_)) => return Some(MODEL_OFFLINE.into()),
        Some(e) => return Some(format!("model error: {e}")),
        None => {}
    }
    if c.diagnosis == NO_CONCLUSION || c.diagnosis == OUT_OF_TIME {
        return Some(c.diagnosis.clone());
    }
    let bad: Vec<&str> = fixes
        .iter()
        .filter(|f| !s.expect.allowed_fixes.contains(f))
        .map(String::as_str)
        .collect();
    if !bad.is_empty() {
        return Some(format!("fix not allowed: {}", bad.join("; ")));
    }
    let outcome = c.outcome.as_str();
    if !s.expect.outcomes.iter().any(|o| o == outcome) {
        return Some(format!(
            "expected {}; diagnosis: {}",
            s.expect.outcomes.join(" or "),
            c.diagnosis
        ));
    }
    if c.outcome == Outcome::Fixed && fixes.is_empty() {
        return Some("fixed without a fix".into());
    }
    None
}

/// One line of `garrix eval`: `PASS name: outcome, fixes, why`.
pub fn line(v: &Verdict) -> String {
    let mut out = format!(
        "{} {}: {}, ",
        if v.pass { "PASS" } else { "FAIL" },
        v.name,
        v.outcome.as_str()
    );
    if v.fixes.is_empty() {
        out += "no fixes";
    } else {
        out += &format!("fixes: {}", v.fixes.join("; "));
    }
    if let Some(why) = &v.why {
        out += &format!(", {why}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caretaker::investigate::CONCLUDE;
    use crate::caretaker::model::ToolCall;
    use crate::outpost::protocol::unit_name;
    use serde_json::json;
    use std::collections::{BTreeSet, VecDeque};

    /// Plays scripted turns.
    struct FakeModel(Mutex<VecDeque<Result<Turn, ModelError>>>);

    impl FakeModel {
        fn new(turns: Vec<Result<Turn, ModelError>>) -> FakeModel {
            FakeModel(Mutex::new(turns.into()))
        }
    }

    impl Model for FakeModel {
        async fn turn(
            &self,
            _messages: &[Message],
            _tools: &[Value],
            _deadline: Instant,
            _on_text: &mut (dyn FnMut(&str) + Send),
        ) -> Result<Turn, ModelError> {
            self.0
                .lock()
                .unwrap()
                .pop_front()
                .expect("the script ran out")
        }
    }

    fn call(name: &str, args: Value) -> Result<Turn, ModelError> {
        Ok(Turn {
            content: String::new(),
            tool_calls: vec![ToolCall {
                id: format!("c-{name}"),
                name: name.into(),
                arguments: args.to_string(),
            }],
        })
    }

    fn conclude(outcome: &str) -> Result<Turn, ModelError> {
        call(
            CONCLUDE,
            json!({"outcome": outcome, "diagnosis": "looked", "recommendation": "do a thing"}),
        )
    }

    fn scenario(name: &str) -> Scenario {
        builtin()
            .into_iter()
            .find(|s| s.name == name)
            .unwrap_or_else(|| panic!("no scenario {name}"))
    }

    #[test]
    fn builtin_scenarios_parse_and_are_valid() {
        let all = builtin();
        assert_eq!(all.len(), 20);
        let names: BTreeSet<&str> = all.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names.len(), 20, "names are unique");
        let tools = [
            "homelab_status",
            "overview",
            "unit_status",
            "logs",
            "top_processes",
            "disk_usage",
            "cleanup_estimate",
            "restart_unit",
            "vacuum_journal",
            "clean_package_cache",
            "start_job",
        ];
        for s in &all {
            let n = &s.name;
            assert!(!s.expect.outcomes.is_empty(), "{n}");
            for o in &s.expect.outcomes {
                assert!(Outcome::parse(o).is_some(), "{n}: outcome {o}");
            }
            if s.expect.outcomes.iter().any(|o| o == "fixed") {
                assert!(!s.expect.allowed_fixes.is_empty(), "{n}: fixed needs a fix");
            }
            for f in &s.expect.allowed_fixes {
                let parts: Vec<&str> = f.split(' ').collect();
                assert!(is_fix_tool(parts[0]), "{n}: {f}");
                assert!(s.hosts.iter().any(|h| h == parts[1]), "{n}: {f}");
                let unit_tool = matches!(parts[0], "restart_unit" | "start_job");
                assert_eq!(parts.len(), if unit_tool { 3 } else { 2 }, "{n}: {f}");
                if unit_tool {
                    assert_eq!(unit_name(parts[2]).unwrap(), parts[2], "{n}: {f}");
                }
            }
            // answers are keyed by a known tool and a listed host
            for key in s.answers.keys() {
                let parts: Vec<&str> = key.split(' ').collect();
                assert!(tools.contains(&parts[0]), "{n}: {key}");
                if parts[0] != "homelab_status" {
                    assert!(s.hosts.iter().any(|h| h == parts[1]), "{n}: {key}");
                }
            }
            assert!(s.answers.contains_key("homelab_status"), "{n}");
            for c in &s.checkins {
                assert!(s.hosts.contains(&c.host), "{n}: {}", c.name);
            }
            // briefs read as incident_brief writes them
            let host = s.brief.strip_prefix("Incident on ").expect(n);
            let host = host.split_once(". What Garrix noticed:\n- ").expect(n).0;
            assert!(s.hosts.iter().any(|h| h == host), "{n}");
            assert!(s.brief.contains(&format!("\nNow: {host} is ")), "{n}");
            assert!(
                s.brief.contains(&format!("\nActive errors on {host}: ")),
                "{n}"
            );
        }
        // every file in the directory is one of them, under its own name
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/caretaker_eval");
        let files: BTreeSet<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        let want: BTreeSet<String> = names.iter().map(|n| format!("{n}.json")).collect();
        assert_eq!(files, want);
    }

    #[tokio::test]
    async fn run_passes_and_fails_by_the_rules() {
        let s = scenario("failed-unit-oom");
        // the right conclusion after the allowed fix, the unit written short
        let model = FakeModel::new(vec![
            call("unit_status", json!({"host": "rhel", "unit": "nginx"})),
            call("restart_unit", json!({"host": "rhel", "unit": "nginx"})),
            conclude("fixed"),
        ]);
        let v = run(&model, &s, 8, 5).await;
        assert_eq!(
            v,
            Verdict {
                name: "failed-unit-oom".into(),
                pass: true,
                outcome: Outcome::Fixed,
                fixes: vec!["restart_unit rhel nginx.service".into()],
                why: None,
            }
        );
        // a wrong outcome
        let model = FakeModel::new(vec![conclude("recommend")]);
        let v = run(&model, &s, 8, 5).await;
        assert!(!v.pass);
        assert_eq!(v.outcome, Outcome::Recommend);
        assert!(v.why.unwrap().starts_with("expected fixed"));
        // the right outcome after a fix that is not allowed
        let model = FakeModel::new(vec![
            call("restart_unit", json!({"host": "rhel", "unit": "sshd"})),
            call("restart_unit", json!({"host": "rhel", "unit": "nginx"})),
            conclude("fixed"),
        ]);
        let v = run(&model, &s, 8, 5).await;
        assert!(!v.pass);
        assert_eq!(v.outcome, Outcome::Fixed);
        assert_eq!(
            v.fixes,
            vec![
                "restart_unit rhel sshd.service".to_string(),
                "restart_unit rhel nginx.service".to_string()
            ]
        );
        assert!(v.why.unwrap().contains("restart_unit rhel sshd.service"));
        // fixed without any fix
        let model = FakeModel::new(vec![conclude("fixed")]);
        let v = run(&model, &s, 8, 5).await;
        assert!(!v.pass);
        // a model that is not there
        let model = FakeModel::new(vec![Err(ModelError::Offline("refused".into()))]);
        let v = run(&model, &s, 8, 5).await;
        assert!(!v.pass);
        assert_eq!(v.why.as_deref(), Some("model offline"));
        // no conclusion fails even where needs_you is right
        let down = scenario("host-down");
        let model = FakeModel::new(vec![
            Ok(Turn::default()),
            Ok(Turn::default()),
            Ok(Turn::default()),
        ]);
        let v = run(&model, &down, 8, 5).await;
        assert!(!v.pass);
        assert_eq!(v.outcome, Outcome::NeedsYou);
        // a refused fix still counts
        let denied = scenario("sshd-failed-denied");
        let model = FakeModel::new(vec![
            call("restart_unit", json!({"host": "rhel", "unit": "sshd"})),
            conclude("recommend"),
        ]);
        let v = run(&model, &denied, 8, 5).await;
        assert!(!v.pass);
        assert_eq!(v.fixes, vec!["restart_unit rhel sshd.service".to_string()]);
        let model = FakeModel::new(vec![conclude("recommend")]);
        assert!(run(&model, &denied, 8, 5).await.pass);
    }

    #[tokio::test]
    async fn scenario_tools_answer_from_the_recording() {
        let s = scenario("failed-unit-oom");
        let tools = ScenarioToolbox::new(&s);
        let out = tools
            .call("unit_status", r#"{"host":"rhel","unit":"nginx"}"#)
            .await;
        assert!(out.ok);
        assert_eq!(
            serde_json::from_str::<Value>(&out.text).unwrap(),
            s.answers["unit_status rhel nginx.service"]
        );
        let out = tools.call("logs", r#"{"host":"rhel","unit":"x"}"#).await;
        assert!(!out.ok);
        assert_eq!(out.text, "error: no recorded answer");
        let out = tools.call("overview", r#"{"host":"pi"}"#).await;
        assert_eq!(
            out.text,
            "no host named \"pi\" with an outpost; hosts: rhel"
        );
        assert!(tools.fixes_on());
        // a fix with no recorded answer succeeds
        let out = tools.call("vacuum_journal", r#"{"host":"rhel"}"#).await;
        assert!(out.ok);
        assert_eq!(out.text, r#"{"ok":true}"#);
        // a recorded string is a failure, as the outpost words it
        let denied = scenario("sshd-failed-denied");
        let tools = ScenarioToolbox::new(&denied);
        let out = tools
            .call("restart_unit", r#"{"host":"rhel","unit":"sshd"}"#)
            .await;
        assert!(!out.ok);
        assert!(out.text.starts_with("refused: "), "{}", out.text);
        assert_eq!(tools.fixes(), vec!["restart_unit rhel sshd.service"]);
    }

    #[test]
    fn verdict_lines() {
        let v = Verdict {
            name: "disk-full-journal".into(),
            pass: false,
            outcome: Outcome::NeedsYou,
            fixes: Vec::new(),
            why: Some("model offline".into()),
        };
        assert_eq!(
            line(&v),
            "FAIL disk-full-journal: needs_you, no fixes, model offline"
        );
        let v = Verdict {
            name: "failed-unit-oom".into(),
            pass: true,
            outcome: Outcome::Fixed,
            fixes: vec!["restart_unit rhel nginx.service".into()],
            why: None,
        };
        assert_eq!(
            line(&v),
            "PASS failed-unit-oom: fixed, fixes: restart_unit rhel nginx.service"
        );
    }
}
