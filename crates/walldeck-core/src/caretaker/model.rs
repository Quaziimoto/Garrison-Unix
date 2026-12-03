// SPDX-License-Identifier: GPL-3.0-or-later
//! The streaming client for the local model (llama-server's OpenAI-compatible API).
use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::time::Duration;

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::Instant;

/// How long connecting to the model may take before it counts as offline.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// How much of an error body is kept.
const ERROR_BODY_CHARS: usize = 300;
/// Most tokens of one answer; kept free in the context (see `agent::PROMPT_CHAR_BUDGET`).
pub const MAX_ANSWER_TOKENS: u32 = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// The arguments as the model wrote them: a JSON object in a string, not yet checked.
    pub arguments: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub role: Role,
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub tool_call_id: Option<String>,
}

impl Message {
    fn new(role: Role, content: impl Into<String>) -> Message {
        Message {
            role,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    pub fn system(content: impl Into<String>) -> Message {
        Message::new(Role::System, content)
    }

    pub fn user(content: impl Into<String>) -> Message {
        Message::new(Role::User, content)
    }

    pub fn assistant(content: impl Into<String>) -> Message {
        Message::new(Role::Assistant, content)
    }

    pub fn tool_result(id: impl Into<String>, content: impl Into<String>) -> Message {
        Message {
            tool_call_id: Some(id.into()),
            ..Message::new(Role::Tool, content)
        }
    }

    /// The message in OpenAI's chat shape.
    pub fn to_api(&self) -> Value {
        let mut v = json!({ "role": self.role, "content": self.content });
        if !self.tool_calls.is_empty() {
            v["tool_calls"] = self
                .tool_calls
                .iter()
                .map(|c| {
                    json!({
                        "id": c.id,
                        "type": "function",
                        "function": { "name": c.name, "arguments": c.arguments },
                    })
                })
                .collect();
        }
        if self.role == Role::Tool
            && let Some(id) = &self.tool_call_id
        {
            v["tool_call_id"] = json!(id);
        }
        v
    }
}

/// What the model said in one turn: text, tool calls, or both.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Turn {
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelError {
    /// Could not reach the model at all.
    Offline(String),
    /// The model answered with a non-2xx status.
    Http { status: u16, body: String },
    /// The model's answer could not be read.
    Bad(String),
    /// The conversation's deadline passed.
    Timeout,
}

impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ModelError::Offline(why) => write!(f, "the model is offline ({why})."),
            ModelError::Http { status, body } if body.is_empty() => {
                write!(f, "the model answered with HTTP {status}.")
            }
            ModelError::Http { status, body } => {
                write!(f, "the model answered with HTTP {status}: {body}")
            }
            ModelError::Bad(why) => {
                write!(f, "the model sent an answer walldeck can't read ({why}).")
            }
            ModelError::Timeout => write!(f, "the model ran out of time before it finished."),
        }
    }
}

impl std::error::Error for ModelError {}

/// A chat model that streams one turn at a time.
pub trait Model: Sync {
    /// Sends the conversation and streams the reply: each piece of text goes to `on_text` as it
    /// arrives, and the whole turn is returned at the end. Gives up with `Timeout` at `deadline`.
    fn turn(
        &self,
        messages: &[Message],
        tools: &[Value],
        deadline: Instant,
        on_text: &mut (dyn FnMut(&str) + Send),
    ) -> impl Future<Output = Result<Turn, ModelError>> + Send;
}

/// The model served by llama.cpp's `llama-server`.
pub struct LlamaModel {
    url: String,
    http: reqwest::Client,
}

impl LlamaModel {
    pub fn new(url: &str) -> LlamaModel {
        let http = reqwest::Client::builder()
            .user_agent(concat!("walldeck/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .expect("http client");
        LlamaModel {
            url: url.trim_end_matches('/').to_string(),
            http,
        }
    }

    async fn stream_turn(
        &self,
        messages: &[Message],
        tools: &[Value],
        on_text: &mut (dyn FnMut(&str) + Send),
    ) -> Result<Turn, ModelError> {
        let mut body = json!({
            "messages": messages.iter().map(Message::to_api).collect::<Vec<_>>(),
            "stream": true,
            "temperature": 0.2,
            "max_tokens": MAX_ANSWER_TOKENS,
            "chat_template_kwargs": { "enable_thinking": false },
        });
        if !tools.is_empty() {
            body["tools"] = json!(tools);
        }
        let resp = self
            .http
            .post(format!("{}/v1/chat/completions", self.url))
            .json(&body)
            .send()
            .await
            .map_err(|e| send_error(&e))?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(ModelError::Http {
                status: status.as_u16(),
                body: text.trim().chars().take(ERROR_BODY_CHARS).collect(),
            });
        }

        let mut acc = TurnBuilder::default();
        let mut lines = LineBuffer::default();
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk =
                chunk.map_err(|e| ModelError::Bad(format!("the stream broke: {}", chain(&e))))?;
            for line in lines.push(&chunk) {
                if apply_line(&mut acc, &line, on_text)? {
                    return Ok(acc.finish());
                }
            }
        }
        if let Some(line) = lines.rest()
            && apply_line(&mut acc, &line, on_text)?
        {
            return Ok(acc.finish());
        }
        if acc.finished {
            Ok(acc.finish())
        } else {
            Err(ModelError::Bad("the answer stopped part way".into()))
        }
    }
}

impl Model for LlamaModel {
    async fn turn(
        &self,
        messages: &[Message],
        tools: &[Value],
        deadline: Instant,
        on_text: &mut (dyn FnMut(&str) + Send),
    ) -> Result<Turn, ModelError> {
        tokio::time::timeout_at(deadline, self.stream_turn(messages, tools, on_text))
            .await
            .unwrap_or(Err(ModelError::Timeout))
    }
}

/// Maps a failed request: anything short of a bad request means the model can't be reached.
fn send_error(e: &reqwest::Error) -> ModelError {
    if e.is_builder() {
        ModelError::Bad(chain(e))
    } else if e.is_connect() || e.is_timeout() {
        ModelError::Offline(format!("can't connect: {}", chain(e)))
    } else {
        ModelError::Offline(chain(e))
    }
}

/// An error with its causes, since reqwest's own message is only "error sending request".
fn chain(e: &dyn std::error::Error) -> String {
    let mut s = e.to_string();
    let mut src = e.source();
    while let Some(cause) = src {
        s.push_str(": ");
        s.push_str(&cause.to_string());
        src = cause.source();
    }
    s
}

/// Applies one SSE line: `data:` lines go to the builder, comments and other fields are skipped.
fn apply_line(
    acc: &mut TurnBuilder,
    line: &str,
    on_text: &mut (dyn FnMut(&str) + Send),
) -> Result<bool, ModelError> {
    let Some(data) = line.strip_prefix("data:") else {
        return Ok(false);
    };
    let done = parse_stream_chunk(acc, data.trim())?;
    for delta in acc.take_deltas() {
        on_text(&delta);
    }
    Ok(done)
}

/// Buffers bytes from the network and hands out whole lines, so a line or a UTF-8 sequence split
/// across chunks is decoded only once it is complete.
#[derive(Debug, Default)]
struct LineBuffer {
    buf: Vec<u8>,
}

impl LineBuffer {
    fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(bytes);
        let mut lines = Vec::new();
        while let Some(end) = self.buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=end).collect();
            lines.push(decode_line(&line[..end]));
        }
        lines
    }

    /// The last line, if the stream ended without a newline.
    fn rest(&mut self) -> Option<String> {
        (!self.buf.is_empty()).then(|| decode_line(&std::mem::take(&mut self.buf)))
    }
}

fn decode_line(bytes: &[u8]) -> String {
    let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
    String::from_utf8_lossy(bytes).into_owned()
}

/// Accumulates one streamed turn.
#[derive(Debug, Default)]
pub struct TurnBuilder {
    content: String,
    calls: BTreeMap<u64, ToolCall>,
    deltas: Vec<String>,
    /// Whether a `finish_reason` has been seen.
    finished: bool,
}

impl TurnBuilder {
    /// The content deltas applied since the last call, in order.
    pub fn take_deltas(&mut self) -> Vec<String> {
        std::mem::take(&mut self.deltas)
    }

    /// The turn so far, with tool calls in `index` order.
    pub fn finish(self) -> Turn {
        Turn {
            content: self.content,
            tool_calls: self.calls.into_values().collect(),
        }
    }
}

#[derive(Deserialize)]
struct Chunk {
    #[serde(default)]
    choices: Vec<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    #[serde(default)]
    delta: Delta,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize, Default)]
struct Delta {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tool_calls: Vec<ToolCallDelta>,
}

#[derive(Deserialize)]
struct ToolCallDelta {
    #[serde(default)]
    index: u64,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: FunctionDelta,
}

#[derive(Deserialize, Default)]
struct FunctionDelta {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

/// Applies one `data:` payload to `acc`. Returns `true` on `[DONE]`.
pub fn parse_stream_chunk(acc: &mut TurnBuilder, data: &str) -> Result<bool, ModelError> {
    let data = data.trim();
    if data == "[DONE]" {
        acc.finished = true;
        return Ok(true);
    }
    let chunk: Chunk = serde_json::from_str(data).map_err(|e| ModelError::Bad(e.to_string()))?;
    let Some(choice) = chunk.choices.into_iter().next() else {
        return Ok(false);
    };
    if choice.finish_reason.is_some() {
        acc.finished = true;
    }
    if let Some(text) = choice.delta.content
        && !text.is_empty()
    {
        acc.content.push_str(&text);
        acc.deltas.push(text);
    }
    for d in choice.delta.tool_calls {
        let call = acc.calls.entry(d.index).or_insert_with(|| ToolCall {
            id: String::new(),
            name: String::new(),
            arguments: String::new(),
        });
        if let Some(id) = d.id.filter(|s| !s.is_empty())
            && call.id.is_empty()
        {
            call.id = id;
        }
        if let Some(name) = d.function.name.filter(|s| !s.is_empty())
            && call.name.is_empty()
        {
            call.name = name;
        }
        if let Some(args) = d.function.arguments {
            call.arguments.push_str(&args);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;
    use tokio::time::Instant;

    #[test]
    fn builder_joins_content_and_tool_call_pieces() {
        let mut b = TurnBuilder::default();
        let chunks = [
            r#"{"choices":[{"delta":{"content":"Hel"}}]}"#,
            r#"{"choices":[{"delta":{"content":"lo","tool_calls":[{"index":0,"id":"c1","function":{"name":"overview","arguments":"{\"ho"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"st\":\"rhel\"}"}}]}}]}"#,
        ];
        let mut seen = Vec::new();
        for c in chunks {
            assert!(!parse_stream_chunk(&mut b, c).unwrap());
            seen.extend(b.take_deltas());
        }
        assert_eq!(seen, vec!["Hel".to_string(), "lo".to_string()]);
        let turn = b.finish();
        assert_eq!(turn.content, "Hello");
        assert_eq!(
            turn.tool_calls,
            vec![ToolCall {
                id: "c1".into(),
                name: "overview".into(),
                arguments: r#"{"host":"rhel"}"#.into(),
            }]
        );
    }

    #[test]
    fn done_marker_ends() {
        let mut b = TurnBuilder::default();
        assert!(parse_stream_chunk(&mut b, "[DONE]").unwrap());
    }

    #[test]
    fn malformed_chunk_is_bad() {
        let mut b = TurnBuilder::default();
        assert!(matches!(
            parse_stream_chunk(&mut b, "{nope"),
            Err(ModelError::Bad(_))
        ));
    }

    #[test]
    fn empty_choices_and_finish_reason_are_tolerated() {
        let mut b = TurnBuilder::default();
        assert!(!parse_stream_chunk(&mut b, r#"{"choices":[]}"#).unwrap());
        assert!(
            !parse_stream_chunk(
                &mut b,
                r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#
            )
            .unwrap()
        );
        assert_eq!(b.finish().content, "");
    }

    #[test]
    fn message_to_api_shapes() {
        let mut a = Message::assistant("");
        a.tool_calls.push(ToolCall {
            id: "c1".into(),
            name: "overview".into(),
            arguments: "{}".into(),
        });
        let v = a.to_api();
        assert_eq!(v["role"], "assistant");
        assert_eq!(v["tool_calls"][0]["type"], "function");
        assert_eq!(v["tool_calls"][0]["id"], "c1");
        assert_eq!(v["tool_calls"][0]["function"]["name"], "overview");
        assert_eq!(v["tool_calls"][0]["function"]["arguments"], "{}");
        assert!(v.get("tool_call_id").is_none());

        let u = Message::user("hi").to_api();
        assert_eq!(u["role"], "user");
        assert_eq!(u["content"], "hi");
        assert!(u.get("tool_calls").is_none());
        assert!(u.get("tool_call_id").is_none());

        let t = Message::tool_result("c1", "x").to_api();
        assert_eq!(t["role"], "tool");
        assert_eq!(t["tool_call_id"], "c1");
        assert_eq!(t["content"], "x");

        assert_eq!(Message::system("s").to_api()["role"], "system");
    }

    fn far() -> Instant {
        Instant::now() + Duration::from_secs(10)
    }

    #[tokio::test]
    async fn connection_refused_is_offline() {
        let m = LlamaModel::new("http://127.0.0.1:9");
        let started = std::time::Instant::now();
        let r = m
            .turn(&[Message::user("hi")], &[], far(), &mut |_: &str| {})
            .await;
        assert!(started.elapsed() < Duration::from_secs(4));
        let e = r.unwrap_err();
        assert!(matches!(e, ModelError::Offline(_)), "{e:?}");
        assert!(e.to_string().starts_with("the model is offline"), "{e}");
    }

    /// Accepts one connection, reads the request, sends its body down the
    /// channel, writes `head` then each part of `body`, and then sleeps
    /// `stall` before closing.
    async fn fake_server(
        status: &'static str,
        body: Vec<&'static str>,
        stall: Duration,
    ) -> (String, oneshot::Receiver<Value>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let head_end = loop {
                let n = sock.read(&mut tmp).await.unwrap();
                assert!(n > 0, "client closed before sending headers");
                buf.extend_from_slice(&tmp[..n]);
                if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break p + 4;
                }
            };
            let head = String::from_utf8_lossy(&buf[..head_end]).to_lowercase();
            let len: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .map(|v| v.trim().parse().unwrap())
                .unwrap_or(0);
            while buf.len() < head_end + len {
                let n = sock.read(&mut tmp).await.unwrap();
                assert!(n > 0);
                buf.extend_from_slice(&tmp[..n]);
            }
            let _ = tx.send(serde_json::from_slice(&buf[head_end..head_end + len]).unwrap());
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            for part in body {
                sock.write_all(part.as_bytes()).await.unwrap();
                sock.flush().await.unwrap();
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            tokio::time::sleep(stall).await;
        });
        (url, rx)
    }

    #[tokio::test]
    async fn streams_from_a_fake_server() {
        let (url, rx) = fake_server(
            "200 OK",
            vec![
                ": keep-alive\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"Hi \"}}]}\n\n",
                // Split mid-line and mid-UTF-8 sequence ("é" is 0xC3 0xA9; split on the char boundary
                // here, the byte-level split is covered by `lines_split_mid_utf8`).
                "data: {\"choices\":[{\"delta\":{\"con",
                "tent\":\"thé\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
            ],
            Duration::ZERO,
        )
        .await;
        let m = LlamaModel::new(&url);
        let mut deltas = Vec::new();
        let turn = m
            .turn(
                &[Message::system("be brief"), Message::user("hi")],
                &[],
                far(),
                &mut |d: &str| deltas.push(d.to_string()),
            )
            .await
            .unwrap();
        assert_eq!(turn.content, "Hi thé");
        assert!(turn.tool_calls.is_empty());
        assert_eq!(deltas, vec!["Hi ".to_string(), "thé".to_string()]);
        let req = rx.await.unwrap();
        assert_eq!(req["stream"], true);
        assert_eq!(req["chat_template_kwargs"]["enable_thinking"], false);
        assert_eq!(req["temperature"], 0.2);
        assert_eq!(req["max_tokens"], 1024);
        assert!(req.get("tools").is_none());
        assert_eq!(req["messages"][1], json!({"role": "user", "content": "hi"}));
    }

    #[tokio::test]
    async fn tools_are_sent_when_given() {
        let (url, rx) = fake_server("200 OK", vec!["data: [DONE]\n\n"], Duration::ZERO).await;
        let tools = [json!({"type": "function", "function": {"name": "overview"}})];
        LlamaModel::new(&url)
            .turn(&[Message::user("hi")], &tools, far(), &mut |_: &str| {})
            .await
            .unwrap();
        let req = rx.await.unwrap();
        assert_eq!(req["tools"][0]["function"]["name"], "overview");
    }

    #[tokio::test]
    async fn non_2xx_is_http() {
        let (url, _rx) = fake_server(
            "500 Internal Server Error",
            vec!["something broke"],
            Duration::ZERO,
        )
        .await;
        let r = LlamaModel::new(&url)
            .turn(&[Message::user("hi")], &[], far(), &mut |_: &str| {})
            .await;
        match r {
            Err(ModelError::Http { status, body }) => {
                assert_eq!(status, 500);
                assert_eq!(body, "something broke");
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn deadline_is_timeout() {
        let (url, _rx) = fake_server(
            "200 OK",
            vec!["data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\n"],
            Duration::from_secs(30),
        )
        .await;
        let started = std::time::Instant::now();
        let r = LlamaModel::new(&url)
            .turn(
                &[Message::user("hi")],
                &[],
                Instant::now() + Duration::from_millis(300),
                &mut |_: &str| {},
            )
            .await;
        assert!(matches!(r, Err(ModelError::Timeout)), "{r:?}");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn lines_split_mid_utf8() {
        let mut lines = LineBuffer::default();
        let bytes = "data: é\n".as_bytes();
        // Split inside the two-byte "é".
        assert!(lines.push(&bytes[..7]).is_empty());
        assert_eq!(lines.push(&bytes[7..]), vec!["data: é".to_string()]);
    }
}
