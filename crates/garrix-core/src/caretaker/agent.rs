// SPDX-License-Identifier: GPL-3.0-or-later
//! The agent loop: the model asks for tools, Garrix runs them, until it answers.
//!
//! Every outcome is a [`ChatEvent`]; when the client leaves, the loop stops at once and
//! drops whatever model request or read is in flight. A fix call already sent is let
//! finish, whether the client left or the deadline passed.
use std::time::Duration;

use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::caretaker::model::Role;
use crate::caretaker::model::{Message, Model, ModelError, ToolCall, Turn};
use crate::caretaker::records::call_target;
use crate::caretaker::toolbox::{
    CUT_MARK, TOOL_RESULT_CHARS, ToolOutcome, Toolbox, cap_to, is_fix_tool, is_read_tool,
};
use crate::config::Caretaker;

/// Added before the last turn once the model has used all its tool calls. Sent as a
/// user message: Qwen's chat templates refuse a system message after the first.
pub const FINAL_NOTE: &str = "You have used all your tool calls. Answer now with what you found, and say what you could not check.";

/// Sent when the deadline passes during a tool call.
pub const OUT_OF_TIME: &str = "the caretaker ran out of time before finishing";

/// Sent before `Done` when the model never said anything.
pub const NO_ANSWER: &str = "I couldn't put an answer together. Try asking more specifically.";

/// Most characters of system, history, tool calls and tool results sent to the model.
/// At about 3 characters a token, with ~1k tokens of tool schemas and 1024 kept for the
/// answer, this fits llama-server's 8192-token context.
/// Investigations also carry the conclude schema (about 250 tokens) within this margin.
pub const PROMPT_CHAR_BUDGET: usize = 18_000;

/// Most characters of chat history kept; older messages are dropped first.
pub const HISTORY_CHAR_BUDGET: usize = 8_000;

/// Below this much room, tool calls are skipped and the model must answer. The same amount
/// is held back from tool results for the tool-call messages and skip notes that follow.
pub(crate) const MIN_ROOM: usize = 300;

/// The result of a tool call skipped for lack of room.
pub const SKIPPED: &str = "skipped: no room left, answer with what you have";

/// How far one conversation may go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Most tool calls, counted across the whole conversation.
    pub max_steps: u32,
    /// When the conversation gives up.
    pub deadline: Instant,
}

impl Limits {
    /// The configured limits, with the deadline counted from now.
    pub fn from_config(c: &Caretaker) -> Limits {
        Limits {
            max_steps: c.max_steps,
            deadline: Instant::now() + Duration::from_secs(u64::from(c.max_minutes) * 60),
        }
    }
}

/// What the client sees of a conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatEvent {
    /// A tool was called (on `host`, when it got that far).
    Tool { tool: String, host: Option<String> },
    /// A fix tool was called: what it did, or why not, in one line.
    Fix { line: String, ok: bool },
    /// A piece of the model's answer.
    Text(String),
    /// The answer is complete.
    Done,
    /// The conversation failed; one plain sentence.
    Error(String),
}

/// Most characters of a failed fix's reason shown in its line.
const FIX_REASON_CHARS: usize = 200;

/// The line shown for one fix call: `restarted nginx.service on rhel: ok`, or what it
/// was and why it did not work, e.g. `restart_unit nginx.service on rhel: refused: …`.
pub fn fix_line(name: &str, arguments: &str, o: &ToolOutcome) -> String {
    let asked = serde_json::from_str::<Value>(arguments)
        .ok()
        .and_then(|v| v["host"].as_str().map(String::from));
    let host = o.host.clone().or(asked);
    let target = call_target(name, host.as_deref(), arguments);
    if !o.ok {
        return format!("{target}: {}", cap_to(o.text.clone(), FIX_REASON_CHARS));
    }
    let done = match name {
        "restart_unit" => "restarted",
        "start_job" => "started",
        "vacuum_journal" => "vacuumed the journal",
        _ => "cleaned the package cache",
    };
    // the target without its tool name: ` nginx.service on rhel`
    let rest = target.strip_prefix(name).unwrap_or_default();
    format!("{done}{rest}: ok")
}

/// The client left: stop now.
struct Gone;

/// Talks to the model until it answers, running the tools it asks for. Never fails:
/// every outcome is sent as an event, and it returns as soon as the client leaves.
pub async fn run_chat(
    model: &impl Model,
    tools: &impl Toolbox,
    tool_schemas: &[Value],
    system: String,
    history: Vec<Message>,
    limits: Limits,
    events: &mpsc::Sender<ChatEvent>,
) {
    let _ = chat(model, tools, tool_schemas, system, history, limits, events).await;
}

async fn chat(
    model: &impl Model,
    tools: &impl Toolbox,
    tool_schemas: &[Value],
    system: String,
    history: Vec<Message>,
    limits: Limits,
    events: &mpsc::Sender<ChatEvent>,
) -> Result<(), Gone> {
    if events.is_closed() {
        return Err(Gone);
    }
    let mut messages = Vec::with_capacity(history.len() + 1);
    messages.push(Message::system(system));
    messages.extend(trim_history(history));
    // characters sent to the model so far, kept within PROMPT_CHAR_BUDGET
    let mut used: usize = messages.iter().map(chars).sum();
    let mut steps: u32 = 0;
    // whether any answer text reached the client, so it never ends with nothing
    let mut said = false;
    loop {
        let last = steps >= limits.max_steps || room(used) < MIN_ROOM;
        if last {
            messages.push(Message::user(FINAL_NOTE));
        }
        let offered = if last { &[][..] } else { tool_schemas };
        let turn = match model_turn(
            model,
            &messages,
            offered,
            limits.deadline,
            events,
            &mut said,
        )
        .await?
        {
            Ok(turn) => turn,
            Err(e) => return send(events, ChatEvent::Error(e.to_string())).await,
        };
        // on the last turn, tool calls are ignored: its text (if any) is the answer
        if last || turn.tool_calls.is_empty() {
            if !said {
                send(events, ChatEvent::Text(NO_ANSWER.into())).await?;
            }
            return send(events, ChatEvent::Done).await;
        }

        // run the calls that fit in the step limit; only those go into the history,
        // so every call the model sees has its result
        let calls = take_calls(turn.tool_calls, &mut steps, limits.max_steps);
        let mut assistant = Message::assistant(turn.content);
        assistant.tool_calls = calls.clone();
        used += chars(&assistant);
        messages.push(assistant);
        for c in calls {
            let left = room(used);
            if left < MIN_ROOM {
                // still answered, so every call the model sees has its result
                let skipped = Message::tool_result(c.id, SKIPPED);
                used += chars(&skipped);
                messages.push(skipped);
                continue;
            }
            let fix = is_fix_tool(&c.name);
            if fix && Instant::now() >= limits.deadline {
                // none is sent once time is up
                return send(events, ChatEvent::Error(OUT_OF_TIME.into())).await;
            }
            let outcome: ToolOutcome = if fix {
                // a fix once sent is never cancelled: the outpost's own timeouts bound
                // it. The chat runs in its own task, so leaving does not drop it either.
                tools.call(&c.name, &c.arguments).await
            } else {
                tokio::select! {
                    o = tools.call(&c.name, &c.arguments) => o,
                    _ = events.closed() => return Err(Gone),
                    // the read is dropped; the outpost's ssh child is killed with it
                    _ = tokio::time::sleep_until(limits.deadline) => {
                        return send(events, ChatEvent::Error(OUT_OF_TIME.into())).await;
                    }
                }
            };
            if fix {
                // every fix call is shown, refused or not
                let line = fix_line(&c.name, &c.arguments, &outcome);
                send(
                    events,
                    ChatEvent::Fix {
                        line,
                        ok: outcome.ok,
                    },
                )
                .await?;
                if Instant::now() >= limits.deadline {
                    return send(events, ChatEvent::Error(OUT_OF_TIME.into())).await;
                }
            } else if is_read_tool(&c.name) {
                // unknown names are answered for the model, not shown as calls
                send(
                    events,
                    ChatEvent::Tool {
                        tool: c.name,
                        host: outcome.host,
                    },
                )
                .await?;
            }
            let result = fit_result(c.id, outcome.text, left);
            used += chars(&result);
            messages.push(result);
        }
    }
}

/// Keeps the calls that fit in the step limit, counting each one as a step and making
/// up an id (`call_<step>`) where the model gave none.
pub(crate) fn take_calls(calls: Vec<ToolCall>, steps: &mut u32, max_steps: u32) -> Vec<ToolCall> {
    let steps_left = max_steps.saturating_sub(*steps) as usize;
    let mut calls: Vec<ToolCall> = calls.into_iter().take(steps_left).collect();
    for c in &mut calls {
        *steps += 1;
        if c.id.is_empty() {
            c.id = format!("call_{steps}");
        }
    }
    calls
}

/// A tool result cut to fit `left` characters of room (at least [`MIN_ROOM`]).
pub(crate) fn fit_result(id: String, text: String, left: usize) -> Message {
    let fit = TOOL_RESULT_CHARS.min(left - CUT_MARK.chars().count());
    Message::tool_result(id, cap_to(text, fit))
}

/// Room left for tool results, after holding back [`MIN_ROOM`].
pub(crate) fn room(used: usize) -> usize {
    PROMPT_CHAR_BUDGET.saturating_sub(used + MIN_ROOM)
}

/// The characters of a message that count against the budget.
pub(crate) fn chars(m: &Message) -> usize {
    m.content.chars().count()
        + m.tool_calls
            .iter()
            .map(|c| c.id.chars().count() + c.name.chars().count() + c.arguments.chars().count())
            .sum::<usize>()
}

/// Drops the oldest messages until the history fits [`HISTORY_CHAR_BUDGET`] and starts
/// with a user message. The newest message is always kept.
fn trim_history(history: Vec<Message>) -> Vec<Message> {
    let mut total: usize = history.iter().map(chars).sum();
    let mut start = 0;
    while start + 1 < history.len()
        && (total > HISTORY_CHAR_BUDGET || history[start].role != Role::User)
    {
        total -= chars(&history[start]);
        start += 1;
    }
    history.into_iter().skip(start).collect()
}

async fn send(events: &mpsc::Sender<ChatEvent>, e: ChatEvent) -> Result<(), Gone> {
    events.send(e).await.map_err(|_| Gone)
}

/// One model turn, its text forwarded as it streams, given up when the client leaves.
async fn model_turn(
    model: &impl Model,
    messages: &[Message],
    tools: &[Value],
    deadline: Instant,
    events: &mpsc::Sender<ChatEvent>,
    said: &mut bool,
) -> Result<Result<Turn, ModelError>, Gone> {
    // `on_text` can't wait for room in `events`, so pieces pass through a local queue
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let mut on_text = move |s: &str| {
        if !s.is_empty() {
            let _ = tx.send(s.to_string());
        }
    };
    let turn = model.turn(messages, tools, deadline, &mut on_text);
    tokio::pin!(turn);
    let result = loop {
        tokio::select! {
            r = &mut turn => break r,
            Some(piece) = rx.recv() => {
                *said |= !piece.trim().is_empty();
                send(events, ChatEvent::Text(piece)).await?;
            }
            _ = events.closed() => return Err(Gone),
        }
    };
    while let Ok(piece) = rx.try_recv() {
        *said |= !piece.trim().is_empty();
        send(events, ChatEvent::Text(piece)).await?;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::sync::mpsc;

    type Reply = Result<Turn, ModelError>;
    type Responder = Box<dyn Fn(&[Value]) -> Reply + Send + Sync>;

    /// Pops scripted replies; once they run out, asks `fallback`.
    struct FakeModel {
        script: Mutex<VecDeque<Reply>>,
        fallback: Responder,
        /// Text sent to `on_text`; when empty, the turn's content goes as one piece.
        pieces: Vec<String>,
        /// The messages and tools of every call.
        calls: Mutex<Vec<(Vec<Message>, Vec<Value>)>>,
    }

    impl FakeModel {
        fn scripted(replies: Vec<Reply>) -> FakeModel {
            FakeModel {
                script: Mutex::new(replies.into()),
                fallback: Box::new(|_| panic!("the script ran out")),
                pieces: Vec::new(),
                calls: Mutex::new(Vec::new()),
            }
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
            _deadline: Instant,
            on_text: &mut (dyn FnMut(&str) + Send),
        ) -> Result<Turn, ModelError> {
            self.calls
                .lock()
                .unwrap()
                .push((messages.to_vec(), tools.to_vec()));
            let next = self.script.lock().unwrap().pop_front();
            let reply = next.unwrap_or_else(|| (self.fallback)(tools));
            if let Ok(t) = &reply {
                if self.pieces.is_empty() {
                    if !t.content.is_empty() {
                        on_text(&t.content);
                    }
                } else {
                    for p in &self.pieces {
                        on_text(p);
                    }
                }
            }
            reply
        }
    }

    struct FakeTools;

    impl Toolbox for FakeTools {
        async fn call(&self, name: &str, _arguments: &str) -> ToolOutcome {
            ToolOutcome {
                host: Some("rhel".into()),
                ok: true,
                text: format!("{name} ok"),
            }
        }
    }

    fn call(id: &str, name: &str) -> Turn {
        Turn {
            content: String::new(),
            tool_calls: vec![ToolCall {
                id: id.into(),
                name: name.into(),
                arguments: "{}".into(),
            }],
        }
    }

    fn answer(text: &str) -> Turn {
        Turn {
            content: text.into(),
            tool_calls: Vec::new(),
        }
    }

    fn limits(max_steps: u32) -> Limits {
        Limits {
            max_steps,
            deadline: Instant::now() + Duration::from_secs(60),
        }
    }

    fn schema() -> Vec<Value> {
        vec![serde_json::json!({"type": "function", "function": {"name": "overview"}})]
    }

    /// Runs a chat to the end and returns every event sent.
    async fn run(model: &FakeModel, max_steps: u32) -> Vec<ChatEvent> {
        let (tx, mut rx) = mpsc::channel(64);
        let history = vec![Message::user("how is rhel?")];
        run_chat(
            model,
            &FakeTools,
            &schema(),
            "SYS".into(),
            history,
            limits(max_steps),
            &tx,
        )
        .await;
        drop(tx);
        let mut out = Vec::new();
        while let Some(e) = rx.recv().await {
            out.push(e);
        }
        out
    }

    fn text(s: &str) -> ChatEvent {
        ChatEvent::Text(s.into())
    }

    fn rhel_tool(name: &str) -> ChatEvent {
        ChatEvent::Tool {
            tool: name.into(),
            host: Some("rhel".into()),
        }
    }

    #[tokio::test]
    async fn answer_without_tools() {
        let mut model = FakeModel::scripted(vec![Ok(answer("All fine"))]);
        model.pieces = vec!["All ".into(), "fine".into()];
        let events = run(&model, 8).await;
        assert_eq!(events, vec![text("All "), text("fine"), ChatEvent::Done]);
        let calls = model.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0[0], Message::system("SYS"));
        assert_eq!(calls[0].0[1], Message::user("how is rhel?"));
        assert_eq!(calls[0].1, schema());
    }

    #[tokio::test]
    async fn tool_then_answer() {
        let model =
            FakeModel::scripted(vec![Ok(call("c1", "overview")), Ok(answer("rhel is fine"))]);
        let events = run(&model, 8).await;
        assert_eq!(
            events,
            vec![rhel_tool("overview"), text("rhel is fine"), ChatEvent::Done]
        );
        let calls = model.calls();
        assert_eq!(calls.len(), 2);
        let msgs = &calls[1].0;
        let n = msgs.len();
        assert_eq!(msgs[n - 2].role, Role::Assistant);
        assert_eq!(msgs[n - 2].tool_calls, call("c1", "overview").tool_calls);
        assert_eq!(msgs[n - 1], Message::tool_result("c1", "overview ok"));
    }

    #[tokio::test]
    async fn step_limit_forces_an_answer() {
        let mut model = FakeModel::scripted(Vec::new());
        model.fallback = Box::new(|tools| {
            Ok(if tools.is_empty() {
                answer("best effort")
            } else {
                call("c", "overview")
            })
        });
        let events = run(&model, 2).await;
        let tools = events
            .iter()
            .filter(|e| matches!(e, ChatEvent::Tool { .. }))
            .count();
        assert_eq!(tools, 2);
        assert_eq!(events.last(), Some(&ChatEvent::Done));
        assert!(events.contains(&text("best effort")));
        let calls = model.calls();
        let (msgs, tools) = calls.last().unwrap();
        assert!(tools.is_empty());
        assert_eq!(msgs.last(), Some(&Message::user(FINAL_NOTE)));
        assert_eq!(
            FINAL_NOTE,
            "You have used all your tool calls. Answer now with what you found, and say what you could not check."
        );
    }

    #[tokio::test]
    async fn last_turn_tool_calls_still_end_with_done() {
        let mut model = FakeModel::scripted(Vec::new());
        model.fallback = Box::new(|_| {
            let mut t = call("c", "overview");
            t.content = "partial".into();
            Ok(t)
        });
        let events = run(&model, 1).await;
        assert_eq!(
            events,
            vec![
                text("partial"),
                rhel_tool("overview"),
                text("partial"),
                ChatEvent::Done
            ]
        );
        assert_eq!(model.calls().len(), 2);
    }

    #[tokio::test]
    async fn extra_calls_beyond_budget_are_dropped() {
        let mut turn = call("a", "overview");
        turn.tool_calls.extend(call("b", "logs").tool_calls);
        turn.tool_calls.extend(call("c", "disk_usage").tool_calls);
        let model = FakeModel::scripted(vec![Ok(turn), Ok(answer("done"))]);
        let events = run(&model, 2).await;
        assert_eq!(
            events,
            vec![
                rhel_tool("overview"),
                rhel_tool("logs"),
                text("done"),
                ChatEvent::Done
            ]
        );
        // every tool call the model sees has its result
        let calls = model.calls();
        let msgs = &calls[1].0;
        let asked: usize = msgs.iter().map(|m| m.tool_calls.len()).sum();
        let answered = msgs.iter().filter(|m| m.role == Role::Tool).count();
        assert_eq!((asked, answered), (2, 2));
        let assistant = msgs.iter().find(|m| m.role == Role::Assistant).unwrap();
        let ids: Vec<_> = assistant.tool_calls.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["a", "b"]);
    }

    #[tokio::test]
    async fn empty_ids_are_made_up() {
        let mut model = FakeModel::scripted(vec![Ok(call("", "overview"))]);
        model.fallback = Box::new(|tools| {
            Ok(if tools.is_empty() {
                answer("x")
            } else {
                call("", "")
            })
        });
        let events = run(&model, 2).await;
        // an empty name still goes to the toolbox, which answers for it, but no call
        // is shown
        assert!(!events.contains(&rhel_tool("")));
        let calls = model.calls();
        let msgs = &calls.last().unwrap().0;
        let ids: Vec<_> = msgs
            .iter()
            .flat_map(|m| m.tool_calls.iter().map(|c| c.id.clone()))
            .collect();
        let result_ids: Vec<_> = msgs.iter().filter_map(|m| m.tool_call_id.clone()).collect();
        assert_eq!(ids, vec!["call_1", "call_2"]);
        assert_eq!(result_ids, ids);
    }

    #[tokio::test]
    async fn empty_final_answer_gets_fallback_text() {
        // the last, tool-less turn asks for a tool again and says nothing
        let mut model = FakeModel::scripted(Vec::new());
        model.fallback = Box::new(|_| Ok(call("c", "overview")));
        let events = run(&model, 1).await;
        assert_eq!(
            events,
            vec![rhel_tool("overview"), text(NO_ANSWER), ChatEvent::Done]
        );
        assert_eq!(
            NO_ANSWER,
            "I couldn't put an answer together. Try asking more specifically."
        );
        // an empty answer with no tools at all gets it too
        let model = FakeModel::scripted(vec![Ok(answer(""))]);
        assert_eq!(run(&model, 8).await, vec![text(NO_ANSWER), ChatEvent::Done]);
        // whitespace is not an answer
        let model = FakeModel::scripted(vec![Ok(answer("  \n"))]);
        assert_eq!(
            run(&model, 8).await,
            vec![text("  \n"), text(NO_ANSWER), ChatEvent::Done]
        );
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

    #[tokio::test]
    async fn deadline_during_tool_call_ends_with_error() {
        let model = FakeModel::scripted(vec![Ok(call("c1", "overview"))]);
        let (tx, mut rx) = mpsc::channel(64);
        let schemas = schema();
        let chat = run_chat(
            &model,
            &SlowTools,
            &schemas,
            "SYS".into(),
            vec![Message::user("hi")],
            Limits {
                max_steps: 8,
                deadline: Instant::now() + Duration::from_millis(200),
            },
            &tx,
        );
        tokio::time::timeout(Duration::from_secs(1), chat)
            .await
            .expect("run_chat returns soon after the deadline");
        drop(tx);
        let mut last = None;
        while let Some(e) = rx.recv().await {
            last = Some(e);
        }
        assert_eq!(
            last,
            Some(ChatEvent::Error(
                "the caretaker ran out of time before finishing".into()
            ))
        );
    }

    #[tokio::test]
    async fn history_is_trimmed_to_budget() {
        // oldest first: assistant, user, ..., user (the newest)
        let history: Vec<Message> = (0..12)
            .map(|i| {
                let text = format!("{i:02}{}", "x".repeat(2998));
                if i % 2 == 0 {
                    Message::assistant(text)
                } else {
                    Message::user(text)
                }
            })
            .collect();
        let newest = history.last().unwrap().clone();
        let model = FakeModel::scripted(vec![Ok(answer("ok"))]);
        let (tx, _rx) = mpsc::channel(64);
        let schemas = schema();
        run_chat(
            &model,
            &FakeTools,
            &schemas,
            "SYS".into(),
            history,
            limits(8),
            &tx,
        )
        .await;
        let calls = model.calls();
        let seen = &calls[0].0[1..];
        assert!(seen.iter().map(chars).sum::<usize>() <= HISTORY_CHAR_BUDGET);
        assert_eq!(seen[0].role, Role::User);
        assert_eq!(seen.last(), Some(&newest));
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
    async fn tool_output_stays_within_prompt_budget() {
        let mut model = FakeModel::scripted(Vec::new());
        model.fallback = Box::new(|tools| {
            Ok(if tools.is_empty() {
                answer("done")
            } else {
                call("c", "overview")
            })
        });
        let (tx, mut rx) = mpsc::channel(64);
        let schemas = schema();
        run_chat(
            &model,
            &BigTools,
            &schemas,
            "S".repeat(3000),
            vec![Message::user("q".repeat(4000))],
            limits(8),
            &tx,
        )
        .await;
        drop(tx);
        let mut events = Vec::new();
        while let Some(e) = rx.recv().await {
            events.push(e);
        }
        let calls = model.calls();
        for (msgs, _) in &calls {
            let total: usize = msgs.iter().map(chars).sum();
            assert!(total <= PROMPT_CHAR_BUDGET + FINAL_NOTE.len(), "{total}");
        }
        let (msgs, tools) = calls.last().unwrap();
        assert!(tools.is_empty(), "a final no-tools turn happened");
        assert_eq!(msgs.last(), Some(&Message::user(FINAL_NOTE)));
        // the budget ended it, not the step limit, and some result was cut to fit
        let ran = events
            .iter()
            .filter(|e| matches!(e, ChatEvent::Tool { .. }))
            .count();
        assert!(ran < 8, "{ran}");
        assert!(msgs.iter().any(|m| m.content.ends_with(CUT_MARK)));
        assert_eq!(events.last(), Some(&ChatEvent::Done));
    }

    #[tokio::test]
    async fn calls_without_room_are_skipped_but_answered() {
        // one turn asks for many calls; those past the budget get the skip note
        let mut turn = Turn::default();
        for i in 0..8 {
            turn.tool_calls
                .extend(call(&format!("c{i}"), "overview").tool_calls);
        }
        let model = FakeModel::scripted(vec![Ok(turn), Ok(answer("done"))]);
        let (tx, mut rx) = mpsc::channel(64);
        let schemas = schema();
        run_chat(
            &model,
            &BigTools,
            &schemas,
            "SYS".into(),
            vec![Message::user("q")],
            limits(8),
            &tx,
        )
        .await;
        drop(tx);
        let mut ran = 0;
        while let Some(e) = rx.recv().await {
            ran += usize::from(matches!(e, ChatEvent::Tool { .. }));
        }
        let calls = model.calls();
        assert_eq!(calls.len(), 2);
        let (msgs, tools) = &calls[1];
        assert!(tools.is_empty(), "the next turn is the final one");
        let results: Vec<_> = msgs.iter().filter(|m| m.role == Role::Tool).collect();
        assert_eq!(results.len(), 8, "every call has a result");
        let skipped = results.iter().filter(|m| m.content == SKIPPED).count();
        assert!(skipped > 0);
        assert_eq!(ran + skipped, 8);
        assert_eq!(SKIPPED, "skipped: no room left, answer with what you have");
    }

    #[tokio::test]
    async fn only_real_tools_are_shown() {
        let mut turn = call("a", "restart_unit");
        turn.tool_calls.extend(call("b", "frobnicate").tool_calls);
        turn.tool_calls
            .extend(call("c", "homelab_status").tool_calls);
        let model = FakeModel::scripted(vec![Ok(turn), Ok(answer("done"))]);
        let events = run(&model, 8).await;
        assert_eq!(
            events,
            vec![
                ChatEvent::Fix {
                    line: "restarted on rhel: ok".into(),
                    ok: true
                },
                rhel_tool("homelab_status"),
                text("done"),
                ChatEvent::Done
            ]
        );
        // the model still gets a result for every call
        let calls = model.calls();
        let results: Vec<_> = calls[1]
            .0
            .iter()
            .filter_map(|m| m.tool_call_id.as_deref())
            .collect();
        assert_eq!(results, vec!["a", "b", "c"]);
    }

    /// A fix tool that answers as told after `delay`, and notes when it finished.
    struct FixTools {
        delay: Duration,
        ok: bool,
        text: &'static str,
        finished: Arc<AtomicBool>,
        calls: std::sync::atomic::AtomicUsize,
    }

    impl Toolbox for FixTools {
        async fn call(&self, _name: &str, _arguments: &str) -> ToolOutcome {
            self.calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(self.delay).await;
            self.finished.store(true, Ordering::SeqCst);
            ToolOutcome {
                host: self.ok.then(|| "rhel".into()),
                ok: self.ok,
                text: self.text.into(),
            }
        }
    }

    fn fix_tools(delay: Duration, ok: bool, text: &'static str) -> FixTools {
        FixTools {
            delay,
            ok,
            text,
            finished: Arc::new(AtomicBool::new(false)),
            calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn fix_call(id: &str, name: &str, args: Value) -> Turn {
        Turn {
            content: String::new(),
            tool_calls: vec![ToolCall {
                id: id.into(),
                name: name.into(),
                arguments: args.to_string(),
            }],
        }
    }

    /// Runs a chat with `tools` until it ends, dropping the receiver after `leave`
    /// when given; returns the events received.
    async fn run_with(
        model: &FakeModel,
        tools: &impl Toolbox,
        limits: Limits,
        leave: Option<Duration>,
    ) -> Vec<ChatEvent> {
        let (tx, mut rx) = mpsc::channel(64);
        let schemas = schema();
        let chat = run_chat(
            model,
            tools,
            &schemas,
            "SYS".into(),
            vec![Message::user("fix rhel")],
            limits,
            &tx,
        );
        let mut out = Vec::new();
        match leave {
            Some(after) => {
                let gone = async {
                    tokio::time::sleep(after).await;
                    drop(rx);
                };
                tokio::join!(chat, gone);
            }
            None => {
                chat.await;
                drop(tx);
                while let Some(e) = rx.recv().await {
                    out.push(e);
                }
            }
        }
        out
    }

    #[tokio::test]
    async fn fix_calls_are_shown_with_their_result() {
        let args = serde_json::json!({"host": "rhel", "unit": "nginx"});
        let model = FakeModel::scripted(vec![
            Ok(fix_call("a", "restart_unit", args.clone())),
            Ok(answer("restarted")),
        ]);
        let tools = fix_tools(Duration::ZERO, true, "{}");
        let events = run_with(&model, &tools, limits(8), None).await;
        assert_eq!(
            events,
            vec![
                ChatEvent::Fix {
                    line: "restarted nginx.service on rhel: ok".into(),
                    ok: true
                },
                text("restarted"),
                ChatEvent::Done
            ]
        );
        // a refusal is shown too, with its reason
        let model = FakeModel::scripted(vec![
            Ok(fix_call("a", "restart_unit", args)),
            Ok(fix_call(
                "b",
                "vacuum_journal",
                serde_json::json!({"host": "pi"}),
            )),
            Ok(answer("could not")),
        ]);
        let tools = fix_tools(Duration::ZERO, false, "refused: fixes are turned off");
        let events = run_with(&model, &tools, limits(8), None).await;
        assert_eq!(
            &events[..2],
            &[
                ChatEvent::Fix {
                    line: "restart_unit nginx.service on rhel: refused: fixes are turned off"
                        .into(),
                    ok: false
                },
                ChatEvent::Fix {
                    line: "vacuum_journal on pi: refused: fixes are turned off".into(),
                    ok: false
                },
            ]
        );
    }

    #[test]
    fn fix_lines() {
        let ok = |host: &str| ToolOutcome {
            host: Some(host.into()),
            ok: true,
            text: "{}".into(),
        };
        let line = |name: &str, args: Value| fix_line(name, &args.to_string(), &ok("nas"));
        assert_eq!(
            line(
                "start_job",
                serde_json::json!({"host": "nas", "unit": "backup"})
            ),
            "started backup.service on nas: ok"
        );
        assert_eq!(
            line("vacuum_journal", serde_json::json!({"host": "nas"})),
            "vacuumed the journal on nas: ok"
        );
        assert_eq!(
            line("clean_package_cache", serde_json::json!({"host": "nas"})),
            "cleaned the package cache on nas: ok"
        );
        let failed = ToolOutcome {
            host: Some("nas".into()),
            ok: false,
            text: format!("error: {}", "x".repeat(500)),
        };
        let l = fix_line("vacuum_journal", "not json", &failed);
        assert!(l.starts_with("vacuum_journal on nas: error: xxx"), "{l}");
        assert!(l.chars().count() < 260, "{l}");
    }

    #[tokio::test(start_paused = true)]
    async fn deadline_does_not_cancel_a_sent_fix() {
        let model = FakeModel::scripted(vec![Ok(fix_call(
            "a",
            "restart_unit",
            serde_json::json!({"host": "rhel", "unit": "nginx"}),
        ))]);
        let tools = fix_tools(Duration::from_secs(30), true, "{}");
        let l = Limits {
            max_steps: 8,
            deadline: Instant::now() + Duration::from_secs(1),
        };
        let events = run_with(&model, &tools, l, None).await;
        assert!(
            tools.finished.load(Ordering::SeqCst),
            "the fix ran to its end"
        );
        assert_eq!(
            events,
            vec![
                ChatEvent::Fix {
                    line: "restarted nginx.service on rhel: ok".into(),
                    ok: true
                },
                ChatEvent::Error(OUT_OF_TIME.into())
            ]
        );
        assert_eq!(model.calls().len(), 1, "no turn after the deadline");
    }

    #[tokio::test(start_paused = true)]
    async fn no_fix_is_sent_after_the_deadline() {
        let args = serde_json::json!({"host": "rhel", "unit": "nginx"});
        let mut turn = fix_call("a", "restart_unit", args.clone());
        turn.tool_calls
            .extend(fix_call("b", "start_job", args).tool_calls);
        let model = FakeModel::scripted(vec![Ok(turn)]);
        let tools = fix_tools(Duration::from_secs(30), true, "{}");
        let l = Limits {
            max_steps: 8,
            deadline: Instant::now() + Duration::from_secs(1),
        };
        let events = run_with(&model, &tools, l, None).await;
        let fixes = events
            .iter()
            .filter(|e| matches!(e, ChatEvent::Fix { .. }))
            .count();
        assert_eq!(fixes, 1, "{events:?}");
        assert_eq!(
            tools.calls.load(Ordering::SeqCst),
            1,
            "the second was never sent"
        );
        assert_eq!(events.last(), Some(&ChatEvent::Error(OUT_OF_TIME.into())));
    }

    /// Answers with a restart, but only after `delay`.
    struct LateModel {
        delay: Duration,
    }

    impl Model for LateModel {
        async fn turn(
            &self,
            _messages: &[Message],
            _tools: &[Value],
            _deadline: Instant,
            _on_text: &mut (dyn FnMut(&str) + Send),
        ) -> Result<Turn, ModelError> {
            tokio::time::sleep(self.delay).await;
            Ok(fix_call(
                "a",
                "restart_unit",
                serde_json::json!({"host": "rhel", "unit": "nginx"}),
            ))
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_fix_asked_for_after_the_deadline_is_not_sent() {
        let model = LateModel {
            delay: Duration::from_secs(2),
        };
        let tools = fix_tools(Duration::ZERO, true, "{}");
        let (tx, mut rx) = mpsc::channel(64);
        let schemas = schema();
        run_chat(
            &model,
            &tools,
            &schemas,
            "SYS".into(),
            vec![Message::user("fix rhel")],
            Limits {
                max_steps: 8,
                deadline: Instant::now() + Duration::from_secs(1),
            },
            &tx,
        )
        .await;
        drop(tx);
        let mut events = Vec::new();
        while let Some(e) = rx.recv().await {
            events.push(e);
        }
        assert_eq!(tools.calls.load(Ordering::SeqCst), 0, "{events:?}");
        assert_eq!(events, vec![ChatEvent::Error(OUT_OF_TIME.into())]);
    }

    #[tokio::test(start_paused = true)]
    async fn leaving_does_not_cancel_a_sent_fix() {
        let model = FakeModel::scripted(vec![Ok(fix_call(
            "a",
            "restart_unit",
            serde_json::json!({"host": "rhel", "unit": "nginx"}),
        ))]);
        let tools = fix_tools(Duration::from_secs(30), true, "{}");
        run_with(&model, &tools, limits(8), Some(Duration::from_secs(1))).await;
        assert!(
            tools.finished.load(Ordering::SeqCst),
            "the fix ran to its end"
        );
        assert_eq!(model.calls().len(), 1, "no turn after the client left");
    }

    #[tokio::test]
    async fn deadline_ends_with_error() {
        let model = FakeModel::scripted(vec![Err(ModelError::Timeout)]);
        let events = run(&model, 8).await;
        match events.last() {
            Some(ChatEvent::Error(m)) => assert!(!m.is_empty()),
            other => panic!("expected an error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn stops_when_receiver_dropped() {
        let mut model = FakeModel::scripted(Vec::new());
        model.fallback = Box::new(|_| Ok(call("c", "overview")));
        let (tx, rx) = mpsc::channel(64);
        drop(rx);
        let schemas = schema();
        let chat = run_chat(
            &model,
            &FakeTools,
            &schemas,
            "SYS".into(),
            vec![Message::user("hi")],
            limits(8),
            &tx,
        );
        tokio::time::timeout(Duration::from_secs(1), chat)
            .await
            .expect("run_chat returns at once");
        assert!(model.calls().len() <= 1);
    }

    /// Sets its flag when dropped.
    struct Guard(Arc<AtomicBool>);

    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    struct SlowModel {
        dropped: Arc<AtomicBool>,
    }

    impl Model for SlowModel {
        async fn turn(
            &self,
            _messages: &[Message],
            _tools: &[Value],
            _deadline: Instant,
            _on_text: &mut (dyn FnMut(&str) + Send),
        ) -> Result<Turn, ModelError> {
            let _guard = Guard(self.dropped.clone());
            tokio::time::sleep(Duration::from_secs(30)).await;
            Ok(answer("too late"))
        }
    }

    #[tokio::test]
    async fn receiver_dropped_mid_turn_cancels_model() {
        let dropped = Arc::new(AtomicBool::new(false));
        let model = SlowModel {
            dropped: dropped.clone(),
        };
        let (tx, rx) = mpsc::channel(64);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            drop(rx);
        });
        let schemas = schema();
        let chat = run_chat(
            &model,
            &FakeTools,
            &schemas,
            "SYS".into(),
            vec![Message::user("hi")],
            limits(8),
            &tx,
        );
        tokio::time::timeout(Duration::from_secs(1), chat)
            .await
            .expect("run_chat returns soon after the client leaves");
        assert!(dropped.load(Ordering::SeqCst), "the model turn was dropped");
    }

    #[test]
    fn the_chat_can_be_spawned() {
        fn assert_send<T: Send>(_: &T) {}
        let model = FakeModel::scripted(Vec::new());
        let (tx, _rx) = mpsc::channel(1);
        let chat = run_chat(
            &model,
            &FakeTools,
            &[],
            String::new(),
            Vec::new(),
            limits(1),
            &tx,
        );
        assert_send(&chat);
    }

    #[test]
    fn limits_follow_the_config() {
        let c = Caretaker {
            max_steps: 3,
            max_minutes: 2,
            ..Caretaker::default()
        };
        let before = Instant::now();
        let l = Limits::from_config(&c);
        let after = Instant::now();
        assert_eq!(l.max_steps, 3);
        let two_minutes = Duration::from_secs(120);
        assert!(before + two_minutes <= l.deadline && l.deadline <= after + two_minutes);
    }
}
