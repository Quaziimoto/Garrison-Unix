// SPDX-License-Identifier: GPL-3.0-or-later
//! `POST /api/caretaker/ask` against the real router, with a fake llama-server.
use axum::body::Body;
use axum::extract::State;
use axum::response::Response;
use axum::routing::post;
use futures_util::StreamExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use walldeck::client::parse_sse;
use walldeck::server::{App, router};
use walldeck_core::caretaker::records::{ActionMode, NewAction, Outcome};
use walldeck_core::config::Config;
use walldeck_core::hub::Hub;

const BUSY: &str = "the caretaker is busy, try again in a minute";

#[derive(Clone, Copy)]
enum Mode {
    /// "Hi" in two chunks, then the end.
    Hi,
    /// One chunk "H", then nothing, forever.
    Stall,
    /// Calls `homelab_status` on the first request, then answers "Hi".
    Tool,
}

#[derive(Clone)]
struct Fake {
    mode: Mode,
    delay: Duration,
    hits: Arc<AtomicUsize>,
    closed: Arc<AtomicBool>,
}

/// Sets `closed` when the response body is dropped (the connection went away).
struct Guard(Arc<AtomicBool>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn chunk(text: &str) -> String {
    format!(
        "data: {}\n\n",
        serde_json::json!({ "choices": [{ "delta": { "content": text } }] })
    )
}

async fn completions(State(f): State<Fake>) -> Response {
    let n = f.hits.fetch_add(1, Ordering::SeqCst);
    tokio::time::sleep(f.delay).await;
    let guard = Guard(f.closed.clone());
    let parts: Vec<String> = match f.mode {
        Mode::Hi => vec![
            chunk("H"),
            chunk("i"),
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n".into(),
            "data: [DONE]\n\n".into(),
        ],
        Mode::Stall => vec![chunk("H")],
        Mode::Tool if n == 0 => vec![
            format!(
                "data: {}\n\n",
                serde_json::json!({ "choices": [{ "delta": { "tool_calls": [{
                    "index": 0, "id": "c1",
                    "function": { "name": "homelab_status", "arguments": "{}" }
                }] } }] })
            ),
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n".into(),
            "data: [DONE]\n\n".into(),
        ],
        Mode::Tool => vec![
            chunk("Hi"),
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n".into(),
            "data: [DONE]\n\n".into(),
        ],
    };
    let stall = matches!(f.mode, Mode::Stall);
    let body = futures_util::stream::iter(parts)
        .chain(futures_util::stream::poll_fn(move |_| {
            if stall {
                std::task::Poll::Pending
            } else {
                std::task::Poll::Ready(None)
            }
        }))
        .map(move |s| {
            let _ = &guard;
            Ok::<_, std::convert::Infallible>(s)
        });
    Response::builder()
        .header("content-type", "text/event-stream")
        .body(Body::from_stream(body))
        .unwrap()
}

/// Starts the fake model; returns its URL and handle.
async fn fake(mode: Mode, delay: Duration) -> (String, Fake) {
    let f = Fake {
        mode,
        delay,
        hits: Arc::new(AtomicUsize::new(0)),
        closed: Arc::new(AtomicBool::new(false)),
    };
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let app = axum::Router::new()
        .route("/v1/chat/completions", post(completions))
        .with_state(f.clone());
    tokio::spawn(async move { axum::serve(l, app).await });
    (format!("http://{addr}"), f)
}

fn hub(enabled: bool, model_url: &str) -> Arc<Hub> {
    let mut cfg = Config::default();
    cfg.caretaker.enabled = enabled;
    cfg.caretaker.model_url = model_url.into();
    Hub::new(cfg, false)
}

async fn serve(hub: Arc<Hub>, token: Option<&str>) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let token = token.map(str::to_string);
    tokio::spawn(async move {
        axum::serve(
            l,
            router(App {
                hub,
                web_dir: None,
                token,
                config_path: None,
            })
            .into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
    });
    format!("http://{addr}")
}

fn ask_body(text: &str) -> serde_json::Value {
    serde_json::json!({ "messages": [{ "role": "user", "content": text }] })
}

async fn post_ask(base: &str, body: &serde_json::Value) -> reqwest::Response {
    reqwest::Client::new()
        .post(format!("{base}/api/caretaker/ask"))
        .json(body)
        .send()
        .await
        .unwrap()
}

/// Every event of a finished stream.
async fn events(r: reqwest::Response) -> Vec<(String, serde_json::Value)> {
    let text = tokio::time::timeout(Duration::from_secs(10), r.text())
        .await
        .expect("the stream ends")
        .unwrap();
    let (evs, rest) = parse_sse(&text);
    assert_eq!(rest.trim(), "", "nothing left over");
    evs.into_iter()
        .map(|(n, d)| (n, serde_json::from_str(&d).unwrap()))
        .collect()
}

#[tokio::test]
async fn ask_needs_token() {
    let (url, _f) = fake(Mode::Hi, Duration::ZERO).await;
    let base = serve(hub(true, &url), Some("t")).await;
    assert_eq!(post_ask(&base, &ask_body("hi")).await.status(), 401);
}

#[tokio::test]
async fn ask_when_disabled_is_409() {
    let (url, _f) = fake(Mode::Hi, Duration::ZERO).await;
    let base = serve(hub(false, &url), None).await;
    let r = post_ask(&base, &ask_body("hi")).await;
    assert_eq!(r.status(), 409);
    assert!(
        r.text()
            .await
            .unwrap()
            .contains("[caretaker] enabled = false")
    );
}

#[tokio::test]
async fn ask_validates_messages() {
    let (url, f) = fake(Mode::Hi, Duration::ZERO).await;
    let base = serve(hub(true, &url), None).await;
    let msg = |role: &str, content: &str| serde_json::json!({ "role": role, "content": content });
    let thirteen: Vec<_> = (0..13).map(|_| msg("user", "x")).collect();
    for (body, want) in [
        (
            serde_json::json!({ "messages": thirteen }),
            "at most 12 messages",
        ),
        (
            serde_json::json!({ "messages": [msg("user", "a"), msg("assistant", "b")] }),
            "the last message must be from the user",
        ),
        (
            serde_json::json!({ "messages": [msg("system", "a"), msg("user", "b")] }),
            "role must be user or assistant",
        ),
        (
            serde_json::json!({ "messages": [msg("user", &"x".repeat(4001))] }),
            "at most 4000 characters",
        ),
        (
            serde_json::json!({ "messages": [msg("user", "a")], "model": "x" }),
            "expected JSON",
        ),
    ] {
        let r = post_ask(&base, &body).await;
        assert_eq!(r.status(), 400, "{want}");
        let text = r.text().await.unwrap();
        assert!(text.contains(want), "{want}: {text}");
    }
    assert_eq!(f.hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn ask_streams_text_then_done() {
    let (url, _f) = fake(Mode::Hi, Duration::ZERO).await;
    let base = serve(hub(true, &url), None).await;
    let r = post_ask(&base, &ask_body("hello?")).await;
    assert_eq!(r.status(), 200);
    assert!(
        r.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let evs = events(r).await;
    let names: Vec<&str> = evs.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["text", "text", "done"]);
    let joined: String = evs
        .iter()
        .filter_map(|(_, d)| d["delta"].as_str())
        .collect();
    assert_eq!(joined, "Hi");
    assert_eq!(evs[2].1, serde_json::json!({}));
}

#[tokio::test]
async fn ask_when_model_offline_streams_error() {
    let h = hub(true, "http://127.0.0.1:9");
    let base = serve(h.clone(), None).await;
    let started = Instant::now();
    let evs = events(post_ask(&base, &ask_body("hello?")).await).await;
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(evs.len(), 1, "{evs:?}");
    assert_eq!(evs[0].0, "error");
    let msg = evs[0].1["message"].as_str().unwrap();
    assert!(msg.starts_with("the model is offline"), "{msg}");
}

#[tokio::test]
async fn second_ask_waits_then_busy() {
    let (url, f) = fake(Mode::Hi, Duration::from_secs(3)).await;
    let h = hub(true, &url);
    h.set_model_wait(Duration::from_secs(1));
    let base = serve(h.clone(), None).await;
    let first = tokio::spawn({
        let base = base.clone();
        async move { events(post_ask(&base, &ask_body("one")).await).await }
    });
    let wait = Instant::now();
    while f.hits.load(Ordering::SeqCst) == 0 {
        assert!(wait.elapsed() < Duration::from_secs(5), "first ask arrives");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let started = Instant::now();
    let r = post_ask(&base, &ask_body("two")).await;
    let waited = started.elapsed();
    assert_eq!(r.status(), 503);
    assert_eq!(r.text().await.unwrap().trim(), BUSY);
    assert!(
        waited >= Duration::from_millis(900) && waited < Duration::from_millis(2500),
        "{waited:?}"
    );
    let evs = first.await.unwrap();
    assert_eq!(evs.last().unwrap().0, "done");
    assert_eq!(f.hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn client_disconnect_releases_gate() {
    let (url, f) = fake(Mode::Stall, Duration::ZERO).await;
    let h = hub(true, &url);
    let base = serve(h.clone(), None).await;
    let mut r = post_ask(&base, &ask_body("hello?")).await;
    let first = tokio::time::timeout(Duration::from_secs(5), r.chunk())
        .await
        .expect("a first event")
        .unwrap()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&first).starts_with("event: text"),
        "{first:?}"
    );
    assert_eq!(h.model_gate().available_permits(), 0, "held while chatting");
    drop(r);
    let wait = Instant::now();
    while h.model_gate().available_permits() != 1 || !f.closed.load(Ordering::SeqCst) {
        assert!(
            wait.elapsed() < Duration::from_secs(2),
            "permits {}, fake closed {}",
            h.model_gate().available_permits(),
            f.closed.load(Ordering::SeqCst)
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn ask_body_over_256k_is_413() {
    let (url, f) = fake(Mode::Hi, Duration::ZERO).await;
    let base = serve(hub(true, &url), Some("t")).await;
    let r = reqwest::Client::new()
        .post(format!("{base}/api/caretaker/ask"))
        .bearer_auth("t")
        .header("content-type", "application/json")
        .body(format!(
            r#"{{"messages":[{{"role":"user","content":"{}"}}]}}"#,
            "x".repeat(300 * 1024)
        ))
        .send()
        .await
        .unwrap();
    let st = r.status();
    assert_eq!(st, 413, "{}", r.text().await.unwrap());
    assert_eq!(f.hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn ask_logs_tool_calls_as_chat() {
    let (url, _f) = fake(Mode::Tool, Duration::ZERO).await;
    let h = hub(true, &url);
    let base = serve(h.clone(), None).await;
    let evs = events(post_ask(&base, &ask_body("how are things?")).await).await;
    let names: Vec<&str> = evs.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["tool", "text", "done"], "{evs:?}");
    let acts = h.store().chat_actions(0, 10).unwrap();
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert_eq!(acts[0].tool, "homelab_status");
    assert_eq!(
        acts[0].mode,
        walldeck_core::caretaker::records::ActionMode::Chat
    );
    assert_eq!(acts[0].incident, None);
    assert!(acts[0].ok);
}

/// Opens and closes an incident `ago` seconds back; returns its id.
fn seed(hub: &Hub, host: &str, ago: u64, outcome: Outcome, recap: &str) -> i64 {
    let now = walldeck_core::state::now_unix();
    let mut st = hub.store();
    let id = st.open_incident(host, "t", now - ago).unwrap();
    st.close_incident(id, now - ago + 1, outcome, "d", Some("s"), recap)
        .unwrap();
    id
}

async fn get_json(url: String) -> (u16, serde_json::Value) {
    let r = reqwest::get(url).await.unwrap();
    let status = r.status().as_u16();
    (status, r.json().await.unwrap_or_default())
}

#[tokio::test]
async fn incidents_list_and_detail() {
    let h = hub(false, "http://127.0.0.1:1");
    let a = seed(&h, "pi", 3600, Outcome::Recommend, "pi: first");
    let b = seed(&h, "nas", 60, Outcome::NeedsYou, "nas: second");
    {
        let mut st = h.store();
        st.log_action(&NewAction {
            incident: Some(a),
            at: walldeck_core::state::now_unix() - 3500,
            mode: ActionMode::Auto,
            tool: "unit_status",
            host: Some("pi"),
            args: "{}",
            ok: true,
            result: "fine",
        })
        .unwrap();
    }
    let base = serve(h, None).await;
    let (st, v) = get_json(format!("{base}/api/caretaker/incidents?days=7&limit=50")).await;
    assert_eq!(st, 200);
    let ids: Vec<i64> = v
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids, [b, a], "newest first");
    let (st, v) = get_json(format!("{base}/api/caretaker/incidents/{a}")).await;
    assert_eq!(st, 200);
    assert_eq!(v["incident"]["host"], "pi");
    assert_eq!(v["actions"][0]["tool"], "unit_status");
    for q in ["days=0", "days=91", "limit=501"] {
        let r = reqwest::get(format!("{base}/api/caretaker/incidents?{q}"))
            .await
            .unwrap();
        assert_eq!(r.status(), 400, "{q}");
        assert!(r.text().await.unwrap().contains("must be"), "{q}");
    }
}

#[tokio::test]
async fn incident_unknown_is_404() {
    let base = serve(hub(false, "http://127.0.0.1:1"), None).await;
    let r = reqwest::get(format!("{base}/api/caretaker/incidents/99"))
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    assert_eq!(r.text().await.unwrap().trim(), "no such incident");
    let r = reqwest::Client::new()
        .post(format!("{base}/api/caretaker/incidents/99/done"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
}

#[tokio::test]
async fn incident_done_needs_token() {
    let h = hub(false, "http://127.0.0.1:1");
    let id = seed(&h, "pi", 600, Outcome::Recommend, "pi: x");
    let open = h.store().open_incident("nas", "t", 1).unwrap();
    let base = serve(h.clone(), Some("t")).await;
    let c = reqwest::Client::new();
    let url = format!("{base}/api/caretaker/incidents/{id}/done");
    h.refresh_caretaker();
    assert!(h.snapshot().caretaker.waiting.iter().any(|w| w.id == id));
    assert_eq!(c.post(&url).send().await.unwrap().status(), 401);
    let (_, v) = get_json(format!("{base}/api/caretaker/summary")).await;
    assert_eq!(v["waiting"][0]["id"], id);
    assert_eq!(
        c.post(&url).bearer_auth("t").send().await.unwrap().status(),
        204
    );
    assert!(
        !h.snapshot().caretaker.waiting.iter().any(|w| w.id == id),
        "the view was refreshed"
    );
    let (_, v) = get_json(format!("{base}/api/caretaker/summary")).await;
    assert!(v["waiting"].as_array().unwrap().is_empty());
    let again = c.post(&url).bearer_auth("t").send().await.unwrap();
    assert_eq!(again.status(), 409);
    assert_eq!(
        again.text().await.unwrap().trim(),
        "that incident is still open or already done"
    );
    let r = c
        .post(format!("{base}/api/caretaker/incidents/{open}/done"))
        .bearer_auth("t")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 409);
}

#[tokio::test]
async fn summary_counts_last_day() {
    let h = hub(false, "http://127.0.0.1:1");
    seed(&h, "pi", 600, Outcome::NoAction, "pi: quiet");
    seed(&h, "pi", 900, Outcome::Recommend, "pi: look");
    seed(&h, "pi", 3 * 86400, Outcome::NoAction, "pi: old");
    let base = serve(h, None).await;
    let (st, v) = get_json(format!("{base}/api/caretaker/summary")).await;
    assert_eq!(st, 200);
    assert_eq!(
        v["text"],
        "Last 24 h: 2 looked at: 1 suggestion, 1 nothing to do. 1 still waiting on you."
    );
    assert_eq!(v["waiting"].as_array().unwrap().len(), 1);
    assert_eq!(v["waiting"][0]["line"], "pi: look");
}

#[tokio::test]
async fn demo_ask_streams_scripted_answer() {
    // no fake model server: the demo never calls one
    let mut cfg =
        walldeck_core::demo::config(Config::default(), walldeck_core::demo::Scenario::Mixed);
    cfg.caretaker.model_url = "http://127.0.0.1:1".into();
    let h = Hub::new(cfg, true);
    walldeck_core::demo::tick(&h, walldeck_core::demo::Scenario::Mixed, 0.0);
    walldeck_core::demo::tick(&h, walldeck_core::demo::Scenario::Mixed, 2.0);
    let base = serve(h.clone(), None).await;
    let r = post_ask(&base, &ask_body("how are things?")).await;
    assert_eq!(r.status(), 200);
    let evs = events(r).await;
    let names: Vec<&str> = evs.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["tool", "text", "text", "text", "done"], "{evs:?}");
    assert_eq!(evs[0].1["tool"], "homelab_status");
    let text: String = evs
        .iter()
        .filter(|(n, _)| n == "text")
        .map(|(_, d)| d["delta"].as_str().unwrap())
        .collect();
    let n = h.snapshot().hosts.len();
    assert!(
        text.starts_with(&format!("Demo mode: walldeck sees {n} hosts, ")),
        "{text}"
    );
    assert!(
        text.ends_with("Ask the real model on the Pi for more."),
        "{text}"
    );
}
