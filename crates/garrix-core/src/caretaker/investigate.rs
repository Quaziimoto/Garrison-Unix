// SPDX-License-Identifier: GPL-3.0-or-later
//! The background counterpart of chat: the model looks into one incident with the same
//! tools (the fix tools only when fixes are on), and ends by calling `conclude`.
use std::future::Future;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::time::Instant;

use crate::caretaker::agent::{
    MIN_ROOM, OUT_OF_TIME, SKIPPED, chars, fit_result, room, take_calls,
};
use crate::caretaker::model::{Message, Model, ModelError};
use crate::caretaker::records::Outcome;
use crate::caretaker::toolbox::{Toolbox, is_fix_tool};
use crate::hub::BACKGROUND_TURN;

/// The tool the model ends an investigation with. Handled here, never by the toolbox.
pub const CONCLUDE: &str = "conclude";

/// Added before the last turn once the model has used all its tool calls.
pub const CONCLUDE_NOTE: &str =
    "You have used all your tool calls. Call conclude now with what you found.";

/// Added before the last turn when the prompt has no room left for more tool results.
pub const ROOM_NOTE: &str =
    "There's no room left for more tool calls. Call conclude now with what you found.";

/// Added before the one conclude-only turn after the time limit ran out.
pub const OUT_OF_TIME_NOTE: &str = "You are out of time. Call conclude now with what you found.";

/// The result of a tool call cut off, or never run, because the time limit ran out.
pub const NOT_RUN: &str = "not run: out of time";

/// How long the one conclude-only turn after the time limit may take.
pub const OUT_OF_TIME_TURN: Duration = Duration::from_secs(60);

/// Added after the model's first answer in plain text; the tools are still offered.
pub const NUDGE: &str = "Use the tools to look, then call conclude. Don't answer in plain text.";

/// Added before the last turn after a second answer in plain text.
pub const PROSE_NOTE: &str = "Call conclude now with what you found.";

/// The result of a `conclude` call Garrix could not use.
pub const BAD_CONCLUDE: &str = "conclude needs outcome (recommend, no_action or needs_you) and a diagnosis; recommend also needs a recommendation";

/// As [`BAD_CONCLUDE`], when fixes are on and `fixed` is an outcome too.
pub const BAD_CONCLUDE_FIXES: &str = "conclude needs outcome (fixed, recommend, no_action or needs_you) and a diagnosis; recommend also needs a recommendation";

/// The diagnosis when the model never called `conclude` properly.
pub const NO_CONCLUSION: &str = "the caretaker did not reach a conclusion";

/// Most characters of the diagnosis and of the recommendation.
pub const CONCLUSION_CHARS: usize = 300;

/// The `conclude` tool's schema, offered with the other tools and alone on the last turn.
/// `fixed` is an outcome only when fixes are on.
pub fn conclude_schema(fixes: bool) -> Value {
    let (outcomes, described) = if fixes {
        (
            json!(["fixed", "recommend", "no_action", "needs_you"]),
            "fixed: a fix you applied succeeded and the problem is gone; recommend: the owner should take a step; no_action: nothing needs doing; needs_you: you could not tell, or the owner must look.",
        )
    } else {
        (
            json!(["recommend", "no_action", "needs_you"]),
            "recommend: the owner should take a step; no_action: nothing needs doing; needs_you: you could not tell, or the owner must look.",
        )
    };
    json!({
        "type": "function",
        "function": {
            "name": CONCLUDE,
            "description": "End the investigation with what you found. Call it once, last.",
            "parameters": {
                "type": "object",
                "properties": {
                    "outcome": {
                        "type": "string",
                        "enum": outcomes,
                        "description": described,
                    },
                    "diagnosis": {
                        "type": "string",
                        "description": "What you found and how you know, in one or two sentences.",
                    },
                    "recommendation": {
                        "type": "string",
                        "description": "One concrete step for the owner. Required with recommend.",
                    },
                },
                "required": ["outcome", "diagnosis"],
            },
        },
    })
}

/// How an investigation ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conclusion {
    pub outcome: Outcome,
    pub diagnosis: String,
    pub recommendation: Option<String>,
}

/// What an investigation awaits before each model turn, so chat gets the model first. The
/// permit is held for that one turn; the time spent waiting does not count against the
/// deadline.
pub trait TurnGate: Sync {
    fn turn_permit(&self) -> impl Future<Output = Box<dyn Send>> + Send;
}

/// Looks into one incident: at most `max_steps` tool calls and `max_minutes` of model
/// time, then the model must conclude; when the time runs out it gets one conclude-only
/// turn of [`OUT_OF_TIME_TURN`]. No turn holds the model longer than
/// [`BACKGROUND_TURN`]. Never fails: every problem ends in `needs_you`.
/// The fix tools and the `fixed` outcome are offered and accepted only while
/// [`Toolbox::fixes_on`] says so; it is read again every turn.
#[allow(clippy::too_many_arguments)]
pub async fn investigate(
    model: &impl Model,
    tools: &impl Toolbox,
    gate: &impl TurnGate,
    tool_schemas: &[Value],
    system: String,
    brief: String,
    max_steps: u32,
    max_minutes: u32,
) -> Conclusion {
    let budget = Duration::from_secs(u64::from(max_minutes) * 60);
    investigate_within(
        model,
        tools,
        gate,
        tool_schemas,
        system,
        brief,
        max_steps,
        budget,
    )
    .await
}

/// The investigation, with the model time given as a duration (tests use milliseconds).
#[allow(clippy::too_many_arguments)]
async fn investigate_within(
    model: &impl Model,
    tools: &impl Toolbox,
    gate: &impl TurnGate,
    tool_schemas: &[Value],
    system: String,
    brief: String,
    max_steps: u32,
    budget: Duration,
) -> Conclusion {
    let mut messages = vec![Message::system(system), Message::user(brief)];
    // characters sent to the model so far, kept within PROMPT_CHAR_BUDGET
    let mut used: usize = messages.iter().map(chars).sum();
    let mut steps: u32 = 0;
    // pushed out by the time spent waiting for the gate
    let mut deadline = Instant::now() + budget;
    // turns the model answered in plain text: the first is nudged, the second ends it
    let mut prose: u32 = 0;
    // the time ran out: one conclude-only turn is left
    let mut out_of_time = false;
    loop {
        if Instant::now() >= deadline {
            out_of_time = true;
        }
        let note = if out_of_time {
            Some(OUT_OF_TIME_NOTE)
        } else if prose >= 2 {
            Some(PROSE_NOTE)
        } else if steps >= max_steps {
            Some(CONCLUDE_NOTE)
        } else if room(used) < MIN_ROOM {
            Some(ROOM_NOTE)
        } else {
            None
        };
        let last = note.is_some();
        if let Some(note) = note {
            let note = Message::user(note);
            used += chars(&note);
            messages.push(note);
        }
        // the switch is read again each turn: once fixes are off, neither the fix
        // tools nor `fixed` are offered
        let offer = offer(tool_schemas, last, tools.fixes_on());
        let asked = Instant::now();
        let permit = gate.turn_permit().await;
        deadline += asked.elapsed();
        // a turn never holds the model so long that a waiting chat gives up
        let now = Instant::now();
        let ends = if out_of_time {
            now + OUT_OF_TIME_TURN
        } else {
            deadline
        };
        let ends = ends.min(now + BACKGROUND_TURN);
        // the model's text is not shown anywhere; it stays only as the assistant message
        let turn = model.turn(&messages, &offer, ends, &mut |_| {}).await;
        drop(permit);
        let turn = match turn {
            Ok(turn) => turn,
            // the last chance failed: it ends as out of time, whatever the error
            Err(_) if out_of_time => return needs_you(OUT_OF_TIME.into()),
            Err(ModelError::Timeout) => {
                out_of_time = true;
                continue;
            }
            Err(e) => return needs_you(shorten(&format!("the model failed: {e}"))),
        };
        // and again for the answer: `fixed` counts only if fixes are still on
        let fixes = tools.fixes_on();
        let bad_conclude = if fixes {
            BAD_CONCLUDE_FIXES
        } else {
            BAD_CONCLUDE
        };
        // a valid conclude ends it at once; nothing else from this turn runs
        if let Some(c) = turn
            .tool_calls
            .iter()
            .filter(|c| c.name == CONCLUDE)
            .find_map(|c| parse_conclusion(&c.arguments, fixes))
        {
            return c;
        }
        if out_of_time {
            return needs_you(OUT_OF_TIME.into());
        }
        if last {
            return needs_you(NO_CONCLUSION.into());
        }
        if turn.tool_calls.is_empty() {
            prose += 1;
            let assistant = Message::assistant(turn.content);
            used += chars(&assistant);
            messages.push(assistant);
            if prose == 1 {
                let nudge = Message::user(NUDGE);
                used += chars(&nudge);
                messages.push(nudge);
            }
            continue;
        }

        // as in chat: only the calls within the step limit go into the history, and
        // every one of them gets its result
        let calls = take_calls(turn.tool_calls, &mut steps, max_steps);
        let mut assistant = Message::assistant(turn.content);
        assistant.tool_calls = calls.clone();
        used += chars(&assistant);
        messages.push(assistant);
        for c in calls {
            let left = room(used);
            let result = if out_of_time {
                // the calls after the one the deadline cut
                Message::tool_result(c.id, NOT_RUN)
            } else if left < MIN_ROOM {
                Message::tool_result(c.id, SKIPPED)
            } else if c.name == CONCLUDE {
                Message::tool_result(c.id, bad_conclude)
            } else if is_fix_tool(&c.name) {
                // none is sent once time is up, but one sent is never cut: the
                // outpost's own timeouts bound it, and the model hears how it went
                if Instant::now() >= deadline {
                    out_of_time = true;
                    Message::tool_result(c.id, NOT_RUN)
                } else {
                    let outcome = tools.call(&c.name, &c.arguments).await;
                    if Instant::now() >= deadline {
                        out_of_time = true;
                    }
                    fit_result(c.id, outcome.text, left)
                }
            } else {
                let outcome = tokio::select! {
                    o = tools.call(&c.name, &c.arguments) => Some(o),
                    // the call is dropped; the outpost's ssh child is killed with it
                    _ = tokio::time::sleep_until(deadline) => None,
                };
                match outcome {
                    Some(o) => fit_result(c.id, o.text, left),
                    None => {
                        out_of_time = true;
                        Message::tool_result(c.id, NOT_RUN)
                    }
                }
            };
            used += chars(&result);
            messages.push(result);
        }
    }
}

/// What one turn offers: only `conclude` on the last turn, else the tools (without the
/// fix tools when fixes are off) and `conclude`.
fn offer(tool_schemas: &[Value], last: bool, fixes: bool) -> Vec<Value> {
    let mut out: Vec<Value> = if last {
        Vec::new()
    } else {
        tool_schemas
            .iter()
            .filter(|t| fixes || !t["function"]["name"].as_str().is_some_and(is_fix_tool))
            .cloned()
            .collect()
    };
    out.push(conclude_schema(fixes));
    out
}

fn needs_you(diagnosis: String) -> Conclusion {
    Conclusion {
        outcome: Outcome::NeedsYou,
        diagnosis,
        recommendation: None,
    }
}

/// The conclusion in a `conclude` call's arguments, if they make one. `fixed` counts
/// only when fixes are on.
pub fn parse_conclusion(arguments: &str, fixes: bool) -> Option<Conclusion> {
    let args: Value = serde_json::from_str(arguments).ok()?;
    let outcome = match args.get("outcome")?.as_str()? {
        "recommend" => Outcome::Recommend,
        "no_action" => Outcome::NoAction,
        "needs_you" => Outcome::NeedsYou,
        "fixed" if fixes => Outcome::Fixed,
        _ => return None,
    };
    let text = |key: &str| {
        let s = args.get(key)?.as_str()?.trim();
        (!s.is_empty()).then(|| shorten(s))
    };
    let diagnosis = text("diagnosis")?;
    let recommendation = text("recommendation");
    if outcome == Outcome::Recommend && recommendation.is_none() {
        return None;
    }
    Some(Conclusion {
        outcome,
        diagnosis,
        recommendation,
    })
}

/// At most [`CONCLUSION_CHARS`] characters, the last one `…` when cut.
fn shorten(s: &str) -> String {
    match s.char_indices().nth(CONCLUSION_CHARS) {
        None => s.to_string(),
        Some(_) => {
            let mut out: String = s.chars().take(CONCLUSION_CHARS - 1).collect();
            out.push('…');
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caretaker::agent::PROMPT_CHAR_BUDGET;
    use crate::caretaker::model::{Role, ToolCall, Turn};
    use crate::caretaker::toolbox::{TOOL_RESULT_CHARS, ToolOutcome};
    use std::collections::VecDeque;
    use std::sync::Mutex;

    type Reply = Result<Turn, ModelError>;

    /// Pops scripted replies; a turn past its deadline times out.
    struct FakeModel {
        script: Mutex<VecDeque<Reply>>,
        /// The messages and tools of every call.
        calls: Mutex<Vec<(Vec<Message>, Vec<Value>)>>,
        /// The deadline each call was given, and when it was asked.
        deadlines: Mutex<Vec<(Instant, Instant)>>,
    }

    impl FakeModel {
        fn scripted(replies: Vec<Reply>) -> FakeModel {
            FakeModel {
                script: Mutex::new(replies.into()),
                calls: Mutex::new(Vec::new()),
                deadlines: Mutex::new(Vec::new()),
            }
        }

        fn deadlines(&self) -> Vec<(Instant, Instant)> {
            self.deadlines.lock().unwrap().clone()
        }

        fn calls(&self) -> Vec<(Vec<Message>, Vec<Value>)> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl Model for FakeModel {
        async fn turn(
            &self,
            messages: &[Message],
            tools: &[Value],
            deadline: Instant,
            on_text: &mut (dyn FnMut(&str) + Send),
        ) -> Result<Turn, ModelError> {
            self.calls
                .lock()
                .unwrap()
                .push((messages.to_vec(), tools.to_vec()));
            self.deadlines
                .lock()
                .unwrap()
                .push((Instant::now(), deadline));
            if Instant::now() >= deadline {
                return Err(ModelError::Timeout);
            }
            let reply = self
                .script
                .lock()
                .unwrap()
                .pop_front()
                .expect("the script ran out");
            if let Ok(t) = &reply {
                on_text(&t.content);
            }
            reply
        }
    }

    /// Answers every call and remembers it.
    #[derive(Default)]
    struct FakeTools {
        seen: Mutex<Vec<(String, String)>>,
        fixes: bool,
    }

    impl FakeTools {
        fn seen(&self) -> Vec<(String, String)> {
            self.seen.lock().unwrap().clone()
        }
    }

    impl Toolbox for FakeTools {
        async fn call(&self, name: &str, arguments: &str) -> ToolOutcome {
            self.seen
                .lock()
                .unwrap()
                .push((name.into(), arguments.into()));
            ToolOutcome {
                host: Some("rhel".into()),
                ok: true,
                text: format!("{name} ok"),
            }
        }

        fn fixes_on(&self) -> bool {
            self.fixes
        }
    }

    /// Lets every turn through at once.
    struct Open;

    impl TurnGate for Open {
        async fn turn_permit(&self) -> Box<dyn Send> {
            Box::new(())
        }
    }

    /// Waits before every turn, as when chat holds the model.
    struct Busy(Duration);

    impl TurnGate for Busy {
        async fn turn_permit(&self) -> Box<dyn Send> {
            tokio::time::sleep(self.0).await;
            Box::new(())
        }
    }

    fn calls(list: &[(&str, &str, Value)]) -> Turn {
        Turn {
            content: String::new(),
            tool_calls: list
                .iter()
                .map(|(id, name, args)| ToolCall {
                    id: id.to_string(),
                    name: name.to_string(),
                    arguments: args.to_string(),
                })
                .collect(),
        }
    }

    fn one(id: &str, name: &str, args: Value) -> Turn {
        calls(&[(id, name, args)])
    }

    fn answer(text: &str) -> Turn {
        Turn {
            content: text.into(),
            tool_calls: Vec::new(),
        }
    }

    fn read_schemas() -> Vec<Value> {
        vec![json!({"type": "function", "function": {"name": "logs"}})]
    }

    async fn run(model: &FakeModel, tools: &FakeTools, max_steps: u32) -> Conclusion {
        investigate(
            model,
            tools,
            &Open,
            &read_schemas(),
            "SYS".into(),
            "BRIEF".into(),
            max_steps,
            5,
        )
        .await
    }

    fn needs(diagnosis: &str) -> Conclusion {
        Conclusion {
            outcome: Outcome::NeedsYou,
            diagnosis: diagnosis.into(),
            recommendation: None,
        }
    }

    #[test]
    fn conclude_schema_is_a_function_tool() {
        let s = conclude_schema(false);
        assert_eq!(s["type"], "function");
        let f = &s["function"];
        assert_eq!(f["name"], CONCLUDE);
        let p = &f["parameters"];
        assert_eq!(
            p["properties"]["outcome"]["enum"],
            json!(["recommend", "no_action", "needs_you"])
        );
        assert_eq!(p["properties"]["diagnosis"]["type"], "string");
        assert_eq!(p["properties"]["recommendation"]["type"], "string");
        assert_eq!(p["required"], json!(["outcome", "diagnosis"]));
    }

    #[test]
    fn fixed_offered_only_with_fixes() {
        let outcomes = |fixes| {
            conclude_schema(fixes)["function"]["parameters"]["properties"]["outcome"]["enum"]
                .clone()
        };
        assert_eq!(
            outcomes(false),
            json!(["recommend", "no_action", "needs_you"])
        );
        assert_eq!(
            outcomes(true),
            json!(["fixed", "recommend", "no_action", "needs_you"])
        );
        let fixed = json!({"outcome": "fixed", "diagnosis": "restarted nginx; it is up"});
        assert_eq!(
            parse_conclusion(&fixed.to_string(), true),
            Some(Conclusion {
                outcome: Outcome::Fixed,
                diagnosis: "restarted nginx; it is up".into(),
                recommendation: None,
            })
        );
        assert_eq!(parse_conclusion(&fixed.to_string(), false), None);
    }

    #[tokio::test]
    async fn fixed_rejected_when_off() {
        let fixed = json!({"outcome": "fixed", "diagnosis": "restarted nginx"});
        let model = FakeModel::scripted(vec![
            Ok(one("c1", CONCLUDE, fixed.clone())),
            Ok(one(
                "c2",
                CONCLUDE,
                json!({"outcome": "needs_you", "diagnosis": "nginx is down"}),
            )),
        ]);
        let c = run(&model, &FakeTools::default(), 8).await;
        assert_eq!(c, needs("nginx is down"));
        let calls = model.calls();
        assert_eq!(
            calls[1].0.last(),
            Some(&Message::tool_result("c1", BAD_CONCLUDE))
        );
        // with fixes on, the same call ends it and is offered with the tools
        let model = FakeModel::scripted(vec![Ok(one("c1", CONCLUDE, fixed))]);
        let on = FakeTools {
            fixes: true,
            ..FakeTools::default()
        };
        let c = run(&model, &on, 8).await;
        assert_eq!(c.outcome, Outcome::Fixed);
        assert_eq!(
            model.calls()[0].1,
            vec![read_schemas()[0].clone(), conclude_schema(true)]
        );
    }

    #[tokio::test]
    async fn fixes_off_mid_investigation_drops_fixed() {
        use crate::caretaker::records::ActionMode;
        use crate::caretaker::toolbox::{HubToolbox, OutpostCaller, schemas};
        use crate::config::{Config, Host};
        use crate::hub::Hub;
        use crate::outpost::protocol::{Request, Response};
        use crate::remote::RunError;
        use std::pin::Pin;
        use std::sync::Arc;

        /// Answers, then turns fixes off, as the owner might from the settings page.
        struct TurnsFixesOff(Mutex<Option<Arc<Hub>>>);

        impl OutpostCaller for TurnsFixesOff {
            fn call<'a>(
                &'a self,
                _host: &'a Host,
                cfg: &'a Config,
                _req: &'a Request,
            ) -> Pin<Box<dyn Future<Output = Result<Response, RunError>> + Send + 'a>> {
                let hub = self.0.lock().unwrap().take().unwrap();
                let mut off = cfg.clone();
                off.caretaker.fixes = false;
                hub.set_config(off);
                Box::pin(async { Ok(Response::data(json!({"restarted": true}))) })
            }
        }

        let cfg: Config = toml::from_str(
            "[caretaker]\nfixes = true\n\n[[host]]\nname = \"rhel\"\noutpost = true\n",
        )
        .unwrap();
        let hub = Hub::new(cfg.clone(), true);
        let caller = Arc::new(TurnsFixesOff(Mutex::new(Some(hub.clone()))));
        let tools = HubToolbox::with_caller(hub.clone(), caller).logging(ActionMode::Auto, Some(1));
        let fixed = json!({"outcome": "fixed", "diagnosis": "restarted nginx"});
        let model = FakeModel::scripted(vec![
            Ok(one(
                "c1",
                "restart_unit",
                json!({"host": "rhel", "unit": "nginx"}),
            )),
            Ok(one("c2", CONCLUDE, fixed)),
            Ok(one(
                "c3",
                CONCLUDE,
                json!({"outcome": "needs_you", "diagnosis": "fixes were turned off"}),
            )),
        ]);
        let offered = schemas(&cfg);
        let c = investigate(
            &model,
            &tools,
            &Open,
            &offered,
            "SYS".into(),
            "BRIEF".into(),
            8,
            5,
        )
        .await;
        assert_eq!(c, needs("fixes were turned off"));
        let calls = model.calls();
        assert_eq!(calls.len(), 3);
        let names = |tools: &[Value]| -> Vec<String> {
            tools
                .iter()
                .map(|t| t["function"]["name"].as_str().unwrap().to_string())
                .collect()
        };
        // the first turn has the fix tools and `fixed`
        assert!(names(&calls[0].1).contains(&"restart_unit".to_string()));
        assert_eq!(calls[0].1.last(), Some(&conclude_schema(true)));
        // after the switch: neither, and `fixed` was refused
        for (_, tools) in &calls[1..] {
            assert!(
                names(tools).iter().all(|n| !is_fix_tool(n)),
                "{:?}",
                names(tools)
            );
            assert_eq!(tools.last(), Some(&conclude_schema(false)));
        }
        assert_eq!(
            calls[2].0.last(),
            Some(&Message::tool_result("c2", BAD_CONCLUDE))
        );
    }

    #[tokio::test]
    async fn fix_call_is_not_cut_by_the_deadline() {
        use crate::caretaker::records::ActionMode;
        use crate::caretaker::toolbox::{HubToolbox, OutpostCaller, schemas};
        use crate::config::{Config, Host};
        use crate::hub::Hub;
        use crate::outpost::protocol::{Request, Response};
        use crate::remote::RunError;
        use std::pin::Pin;

        /// Every call takes longer than the investigation's whole budget.
        struct SlowOutpost;

        impl OutpostCaller for SlowOutpost {
            fn call<'a>(
                &'a self,
                _host: &'a Host,
                _cfg: &'a Config,
                _req: &'a Request,
            ) -> Pin<Box<dyn Future<Output = Result<Response, RunError>> + Send + 'a>> {
                Box::pin(async {
                    tokio::time::sleep(Duration::from_millis(400)).await;
                    Ok(Response::data(json!({"restarted": true})))
                })
            }
        }

        let cfg: Config = toml::from_str(
            "[caretaker]\nfixes = true\n\n[[host]]\nname = \"rhel\"\noutpost = true\n",
        )
        .unwrap();
        let hub = Hub::new(cfg.clone(), true);
        let tools = HubToolbox::with_caller(hub.clone(), std::sync::Arc::new(SlowOutpost))
            .logging(ActionMode::Auto, Some(1));
        let model = FakeModel::scripted(vec![
            Ok(one(
                "c1",
                "restart_unit",
                json!({"host": "rhel", "unit": "nginx"}),
            )),
            // the one conclude-only turn after the deadline, answered in prose
            Ok(answer("I restarted nginx")),
        ]);
        let offered = schemas(&cfg);
        let c = investigate_within(
            &model,
            &tools,
            &Open,
            &offered,
            "SYS".into(),
            "BRIEF".into(),
            8,
            Duration::from_millis(100),
        );
        let c = tokio::time::timeout(Duration::from_secs(2), c)
            .await
            .expect("the investigation ends after the fix returns");
        assert_eq!(c, needs(OUT_OF_TIME));
        let calls = model.calls();
        assert_eq!(calls.len(), 2, "one conclude-only turn after the deadline");
        assert_eq!(calls[1].1, vec![conclude_schema(true)]);
        let acts = hub.store().actions_for(1).unwrap();
        assert_eq!(acts.len(), 1, "{acts:?}");
        assert_eq!(acts[0].tool, "restart_unit");
        assert!(acts[0].ok, "{acts:?}");
        assert_eq!(acts[0].result, r#"{"restarted":true}"#);
    }

    #[tokio::test]
    async fn concludes_with_recommendation() {
        let model = FakeModel::scripted(vec![
            Ok(one("c1", "logs", json!({"host": "rhel"}))),
            Ok(one(
                "c2",
                CONCLUDE,
                json!({"outcome": "recommend", "diagnosis": "nginx keeps timing out",
                       "recommendation": "raise proxy_read_timeout"}),
            )),
        ]);
        let tools = FakeTools::default();
        let c = run(&model, &tools, 8).await;
        assert_eq!(
            c,
            Conclusion {
                outcome: Outcome::Recommend,
                diagnosis: "nginx keeps timing out".into(),
                recommendation: Some("raise proxy_read_timeout".into()),
            }
        );
        assert_eq!(
            tools.seen(),
            vec![("logs".to_string(), json!({"host": "rhel"}).to_string())]
        );
        let calls = model.calls();
        assert_eq!(calls.len(), 2);
        // first turn: system, brief, and the read tools plus conclude
        assert_eq!(
            calls[0].0,
            vec![Message::system("SYS"), Message::user("BRIEF")]
        );
        assert_eq!(
            calls[0].1,
            vec![read_schemas()[0].clone(), conclude_schema(false)]
        );
        let msgs = &calls[1].0;
        assert_eq!(msgs.last(), Some(&Message::tool_result("c1", "logs ok")));
    }

    #[tokio::test]
    async fn other_outcomes_keep_an_optional_recommendation() {
        let model = FakeModel::scripted(vec![Ok(one(
            "c1",
            CONCLUDE,
            json!({"outcome": "no_action", "diagnosis": "  a one-off  ",
                   "recommendation": "  "}),
        ))]);
        let c = run(&model, &FakeTools::default(), 8).await;
        assert_eq!(
            c,
            Conclusion {
                outcome: Outcome::NoAction,
                diagnosis: "a one-off".into(),
                recommendation: None,
            }
        );
        let model = FakeModel::scripted(vec![Ok(one(
            "c1",
            CONCLUDE,
            json!({"outcome": "needs_you", "diagnosis": "disk failing",
                   "recommendation": "replace the disk"}),
        ))]);
        let c = run(&model, &FakeTools::default(), 8).await;
        assert_eq!(c.outcome, Outcome::NeedsYou);
        assert_eq!(c.recommendation.as_deref(), Some("replace the disk"));
    }

    #[tokio::test]
    async fn no_conclusion_means_needs_you() {
        let model = FakeModel::scripted(vec![
            Ok(answer("rhel looks fine to me")),
            Ok(answer("really, it is fine")),
            Ok(answer("it is fine, trust me")),
        ]);
        let c = run(&model, &FakeTools::default(), 8).await;
        assert_eq!(c, needs("the caretaker did not reach a conclusion"));
        assert_eq!(NO_CONCLUSION, "the caretaker did not reach a conclusion");
        let calls = model.calls();
        assert_eq!(calls.len(), 3);
        // the first answer in prose is nudged, and the tools are still offered
        let (msgs, offered) = &calls[1];
        assert_eq!(
            offered,
            &vec![read_schemas()[0].clone(), conclude_schema(false)]
        );
        assert_eq!(
            msgs[msgs.len() - 2],
            Message::assistant("rhel looks fine to me")
        );
        assert_eq!(
            msgs.last(),
            Some(&Message::user(
                "Use the tools to look, then call conclude. Don't answer in plain text."
            ))
        );
        // the second ends it: the last turn may only conclude
        let (msgs, offered) = &calls[2];
        assert_eq!(offered, &vec![conclude_schema(false)]);
        assert_eq!(
            msgs[msgs.len() - 2],
            Message::assistant("really, it is fine")
        );
        assert_eq!(msgs.last(), Some(&Message::user(PROSE_NOTE)));
    }

    #[tokio::test]
    async fn one_prose_turn_is_forgiven() {
        let model = FakeModel::scripted(vec![
            Ok(answer("I think it is the disk")),
            Ok(one("a", "logs", json!({}))),
            Ok(one(
                "b",
                CONCLUDE,
                json!({"outcome": "no_action", "diagnosis": "fine"}),
            )),
        ]);
        let tools = FakeTools::default();
        let c = run(&model, &tools, 8).await;
        assert_eq!(c.diagnosis, "fine");
        assert_eq!(tools.seen().len(), 1);
    }

    struct BigTools;

    impl Toolbox for BigTools {
        async fn call(&self, _name: &str, _arguments: &str) -> ToolOutcome {
            ToolOutcome {
                host: Some("rhel".into()),
                ok: true,
                text: "y".repeat(TOOL_RESULT_CHARS),
            }
        }
    }

    #[tokio::test]
    async fn no_room_left_then_only_conclude_is_offered() {
        let ids: Vec<String> = (0..8).map(|i| format!("c{i}")).collect();
        let many: Vec<(&str, &str, Value)> = ids
            .iter()
            .map(|id| (id.as_str(), "logs", json!({})))
            .collect();
        let model = FakeModel::scripted(vec![
            Ok(calls(&many)),
            Ok(one(
                "z",
                CONCLUDE,
                json!({"outcome": "needs_you", "diagnosis": "big"}),
            )),
        ]);
        let c = investigate(
            &model,
            &BigTools,
            &Open,
            &read_schemas(),
            "SYS".into(),
            "BRIEF".into(),
            20,
            5,
        )
        .await;
        assert_eq!(c, needs("big"));
        let calls = model.calls();
        assert_eq!(calls.len(), 2);
        let (msgs, offered) = &calls[1];
        assert_eq!(offered, &vec![conclude_schema(false)]);
        assert_eq!(
            msgs.last(),
            Some(&Message::user(
                "There's no room left for more tool calls. Call conclude now with what you found."
            ))
        );
        let results: Vec<_> = msgs.iter().filter(|m| m.role == Role::Tool).collect();
        assert_eq!(results.len(), 8, "every call has a result");
        assert!(results.iter().any(|m| m.content == SKIPPED));
        let total: usize = msgs.iter().map(chars).sum();
        assert!(total <= PROMPT_CHAR_BUDGET + ROOM_NOTE.len(), "{total}");
    }

    #[tokio::test]
    async fn bad_conclude_gets_an_error_then_retries() {
        let model = FakeModel::scripted(vec![
            Ok(one("c1", CONCLUDE, json!({"outcome": "fixed"}))),
            Ok(one(
                "c2",
                CONCLUDE,
                json!({"outcome": "recommend", "diagnosis": "full"}),
            )),
            Ok(one("c3", CONCLUDE, json!("not an object"))),
            Ok(one(
                "c4",
                CONCLUDE,
                json!({"outcome": "no_action", "diagnosis": " "}),
            )),
            Ok(one(
                "c5",
                CONCLUDE,
                json!({"outcome": "no_action", "diagnosis": "ok now"}),
            )),
        ]);
        let tools = FakeTools::default();
        let c = run(&model, &tools, 8).await;
        assert_eq!(
            c,
            Conclusion {
                outcome: Outcome::NoAction,
                diagnosis: "ok now".into(),
                recommendation: None,
            }
        );
        assert!(
            tools.seen().is_empty(),
            "conclude never reaches the toolbox"
        );
        let calls = model.calls();
        assert_eq!(calls.len(), 5);
        for (i, (msgs, _)) in calls.iter().enumerate().skip(1) {
            assert_eq!(
                msgs.last(),
                Some(&Message::tool_result(format!("c{i}"), BAD_CONCLUDE))
            );
        }
        assert_eq!(
            BAD_CONCLUDE,
            "conclude needs outcome (recommend, no_action or needs_you) and a diagnosis; recommend also needs a recommendation"
        );
    }

    #[tokio::test]
    async fn steps_run_out_then_only_conclude_is_offered() {
        let model = FakeModel::scripted(vec![
            Ok(one("", "logs", json!({"host": "rhel"}))),
            Ok(one("", "logs", json!({"host": "rhel", "unit": "nginx"}))),
            Ok(one(
                "c3",
                CONCLUDE,
                json!({"outcome": "needs_you", "diagnosis": "unclear"}),
            )),
        ]);
        let tools = FakeTools::default();
        let c = run(&model, &tools, 2).await;
        assert_eq!(c, needs("unclear"));
        assert_eq!(tools.seen().len(), 2);
        let calls = model.calls();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[1].1.len(), 2, "read tools and conclude");
        let (msgs, offered) = &calls[2];
        assert_eq!(offered, &vec![conclude_schema(false)]);
        assert_eq!(
            msgs.last(),
            Some(&Message::user(
                "You have used all your tool calls. Call conclude now with what you found."
            ))
        );
        // made-up ids, each answered
        let ids: Vec<_> = msgs
            .iter()
            .flat_map(|m| m.tool_calls.iter().map(|c| c.id.clone()))
            .collect();
        let results: Vec<_> = msgs.iter().filter_map(|m| m.tool_call_id.clone()).collect();
        assert_eq!(ids, vec!["call_1", "call_2"]);
        assert_eq!(results, ids);
    }

    #[tokio::test]
    async fn calls_beyond_the_steps_are_dropped() {
        let model = FakeModel::scripted(vec![
            Ok(calls(&[
                ("a", "logs", json!({})),
                ("b", "logs", json!({})),
                ("c", "logs", json!({})),
            ])),
            Ok(one(
                "d",
                CONCLUDE,
                json!({"outcome": "no_action", "diagnosis": "fine"}),
            )),
        ]);
        let tools = FakeTools::default();
        run(&model, &tools, 2).await;
        assert_eq!(tools.seen().len(), 2);
        let calls = model.calls();
        let msgs = &calls[1].0;
        let asked: usize = msgs.iter().map(|m| m.tool_calls.len()).sum();
        let answered = msgs.iter().filter(|m| m.role == Role::Tool).count();
        assert_eq!((asked, answered), (2, 2));
    }

    #[tokio::test]
    async fn conclude_ends_the_turn_at_once() {
        let model = FakeModel::scripted(vec![Ok(calls(&[
            ("a", "logs", json!({})),
            (
                "b",
                CONCLUDE,
                json!({"outcome": "no_action", "diagnosis": "fine"}),
            ),
            ("c", "logs", json!({})),
        ]))]);
        let tools = FakeTools::default();
        let c = run(&model, &tools, 8).await;
        assert_eq!(c.diagnosis, "fine");
        assert!(tools.seen().is_empty(), "nothing else runs");
        assert_eq!(model.calls().len(), 1);
    }

    #[tokio::test]
    async fn the_last_turn_without_conclude_means_needs_you() {
        let model = FakeModel::scripted(vec![
            Ok(one("a", "logs", json!({}))),
            Ok(one("b", "logs", json!({}))),
        ]);
        let tools = FakeTools::default();
        let c = run(&model, &tools, 1).await;
        assert_eq!(c, needs(NO_CONCLUSION));
        assert_eq!(tools.seen().len(), 1);
    }

    #[tokio::test]
    async fn diagnosis_and_recommendation_are_cut_to_300_chars() {
        let model = FakeModel::scripted(vec![Ok(one(
            "c1",
            CONCLUDE,
            json!({"outcome": "recommend", "diagnosis": "d".repeat(1000),
                   "recommendation": format!("  {}", "é".repeat(400))}),
        ))]);
        let c = run(&model, &FakeTools::default(), 8).await;
        assert_eq!(c.diagnosis.chars().count(), 300);
        assert_eq!(c.diagnosis, format!("{}…", "d".repeat(299)));
        let r = c.recommendation.unwrap();
        assert_eq!(r.chars().count(), 300);
        assert!(r.starts_with('é') && r.ends_with('…'));
    }

    #[tokio::test]
    async fn model_errors_mean_needs_you() {
        let model = FakeModel::scripted(vec![Err(ModelError::Offline("refused".into()))]);
        let c = run(&model, &FakeTools::default(), 8).await;
        assert_eq!(
            c,
            needs("the model failed: the model is offline (refused).")
        );
        // running out of time mid-turn reads the same as during a tool call
        let model =
            FakeModel::scripted(vec![Err(ModelError::Timeout), Ok(answer("still looking"))]);
        let c = run(&model, &FakeTools::default(), 8).await;
        assert_eq!(c, needs("the caretaker ran out of time before finishing"));
    }

    #[tokio::test]
    async fn deadline_excludes_gate_wait() {
        let model = FakeModel::scripted(vec![
            Ok(one("a", "logs", json!({}))),
            Ok(one("b", "logs", json!({}))),
            Ok(one(
                "c",
                CONCLUDE,
                json!({"outcome": "no_action", "diagnosis": "fine"}),
            )),
        ]);
        let c = investigate_within(
            &model,
            &FakeTools::default(),
            &Busy(Duration::from_millis(300)),
            &read_schemas(),
            "SYS".into(),
            "BRIEF".into(),
            8,
            Duration::from_millis(500),
        )
        .await;
        assert_eq!(c.outcome, Outcome::NoAction, "{c:?}");
        assert_eq!(c.diagnosis, "fine");
    }

    #[tokio::test]
    async fn running_out_of_model_time_means_needs_you() {
        let model = FakeModel::scripted(vec![
            Ok(one("a", "logs", json!({}))),
            Ok(answer("still looking")),
        ]);
        let schemas = read_schemas();
        let c = investigate_within(
            &model,
            &SlowTools,
            &Open,
            &schemas,
            "SYS".into(),
            "BRIEF".into(),
            8,
            Duration::from_millis(200),
        );
        let c = tokio::time::timeout(Duration::from_secs(1), c)
            .await
            .expect("the investigation stops at its deadline");
        assert_eq!(c, needs(OUT_OF_TIME));
    }

    #[tokio::test(start_paused = true)]
    async fn out_of_time_gets_one_conclude_turn() {
        let concluded = json!({"outcome": "needs_you", "diagnosis": "the logs never came back"});
        let model = FakeModel::scripted(vec![
            Ok(calls(&[("a", "logs", json!({})), ("b", "logs", json!({}))])),
            Ok(one("c", CONCLUDE, concluded)),
        ]);
        let c = investigate_within(
            &model,
            &SlowTools,
            &Open,
            &read_schemas(),
            "SYS".into(),
            "BRIEF".into(),
            8,
            Duration::from_secs(10),
        )
        .await;
        assert_eq!(c, needs("the logs never came back"));
        let calls = model.calls();
        assert_eq!(calls.len(), 2);
        let (msgs, offered) = &calls[1];
        assert_eq!(offered, &vec![conclude_schema(false)]);
        assert_eq!(msgs.last(), Some(&Message::user(OUT_OF_TIME_NOTE)));
        // every call has its result, the cut one and the one never run
        let results: Vec<_> = msgs.iter().filter(|m| m.role == Role::Tool).collect();
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|m| m.content == NOT_RUN), "{results:?}");
        // the turn has its own short deadline
        let (asked, deadline) = model.deadlines()[1];
        assert_eq!(deadline - asked, OUT_OF_TIME_TURN);
        assert_eq!(OUT_OF_TIME_TURN, Duration::from_secs(60));

        // the model answers in prose instead: out of time
        let model = FakeModel::scripted(vec![
            Ok(one("a", "logs", json!({}))),
            Ok(answer("I could not finish")),
        ]);
        let c = investigate_within(
            &model,
            &SlowTools,
            &Open,
            &read_schemas(),
            "SYS".into(),
            "BRIEF".into(),
            8,
            Duration::from_secs(10),
        )
        .await;
        assert_eq!(c, needs(OUT_OF_TIME));
        assert_eq!(model.calls().len(), 2, "only one turn after the deadline");
    }

    #[tokio::test(start_paused = true)]
    async fn background_turn_is_capped_below_model_wait() {
        use crate::hub::{BACKGROUND_TURN, MODEL_WAIT};
        assert_eq!(MODEL_WAIT, Duration::from_secs(120));
        assert_eq!(BACKGROUND_TURN, MODEL_WAIT - Duration::from_secs(10));
        let model = FakeModel::scripted(vec![
            Ok(one("a", "logs", json!({}))),
            Ok(one(
                "b",
                CONCLUDE,
                json!({"outcome": "no_action", "diagnosis": "fine"}),
            )),
        ]);
        // five minutes for the whole investigation
        let c = run(&model, &FakeTools::default(), 8).await;
        assert_eq!(c.diagnosis, "fine");
        let deadlines = model.deadlines();
        assert_eq!(deadlines.len(), 2);
        for (asked, deadline) in deadlines {
            assert!(
                deadline - asked <= Duration::from_secs(110),
                "{:?}",
                deadline - asked
            );
        }
    }

    struct SlowTools;

    impl Toolbox for SlowTools {
        async fn call(&self, _name: &str, _arguments: &str) -> ToolOutcome {
            tokio::time::sleep(Duration::from_secs(30)).await;
            ToolOutcome {
                host: None,
                ok: false,
                text: "too late".into(),
            }
        }
    }

    #[test]
    fn the_investigation_can_be_spawned() {
        fn assert_send<T: Send>(_: &T) {}
        let model = FakeModel::scripted(Vec::new());
        let tools = FakeTools::default();
        let f = investigate(
            &model,
            &tools,
            &Open,
            &[],
            String::new(),
            String::new(),
            1,
            1,
        );
        assert_send(&f);
    }
}
