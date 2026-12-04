// SPDX-License-Identifier: GPL-3.0-or-later
//! HTTP: the JSON API, live updates over Server-Sent Events, and the TV page.
use axum::extract::rejection::{BytesRejection, FailedToBufferBody, JsonRejection};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{Stream, StreamExt};
use garrix_core::caretaker::agent::{ChatEvent, Limits, run_chat};
use garrix_core::caretaker::model::Message;
use garrix_core::caretaker::prompt::system_message;
use garrix_core::caretaker::records::ActionMode;
use garrix_core::caretaker::runner::daily_text;
use garrix_core::caretaker::scripted::model_for;
use garrix_core::caretaker::toolbox::{HubToolbox, schemas};
use garrix_core::errors::store::GroupState;
use garrix_core::errors::{ErrorEvent, Level};
use garrix_core::hub::{CARETAKER_DAYS, CheckinError, Hub, incident_line};
use garrix_core::state::now_unix;
use serde::Deserialize;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_stream::wrappers::{IntervalStream, WatchStream};

#[derive(Clone)]
pub struct App {
    pub hub: Arc<Hub>,
    /// Serve the page from this folder instead of the copy built into the binary,
    /// so edits show on reload without rebuilding.
    pub web_dir: Option<PathBuf>,
    /// `GARRIX_TOKEN`: required as `Authorization: Bearer …` on every write. Unset means
    /// writes are only accepted from this machine.
    pub token: Option<String>,
    /// The config file the settings page saves to; `None` (demo) makes settings read-only.
    pub config_path: Option<PathBuf>,
}

/// The page files built into the binary.
const EMBEDDED: &[(&str, &str, &str)] = &[
    (
        "index.html",
        "text/html; charset=utf-8",
        include_str!("../web/index.html"),
    ),
    (
        "logic.js",
        "text/javascript; charset=utf-8",
        include_str!("../web/logic.js"),
    ),
    (
        "app.js",
        "text/javascript; charset=utf-8",
        include_str!("../web/app.js"),
    ),
    (
        "admin.html",
        "text/html; charset=utf-8",
        include_str!("../web/admin.html"),
    ),
    (
        "chat-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../web/chat-model.js"),
    ),
    (
        "chat.js",
        "text/javascript; charset=utf-8",
        include_str!("../web/chat.js"),
    ),
    (
        "settings.html",
        "text/html; charset=utf-8",
        include_str!("../web/settings.html"),
    ),
    (
        "settings.js",
        "text/javascript; charset=utf-8",
        include_str!("../web/settings.js"),
    ),
    (
        "settings-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../web/settings-model.js"),
    ),
    (
        "style.css",
        "text/css; charset=utf-8",
        include_str!("../web/style.css"),
    ),
];

pub fn router(app: App) -> Router {
    Router::new()
        .route("/", get(|| async { Redirect::temporary("/tv/") }))
        .route("/tv", get(|| async { Redirect::temporary("/tv/") }))
        .route("/tv/", get(|s| page(s, Path("index.html".to_string()))))
        .route("/tv/{file}", get(page))
        .route("/api/state", get(state))
        .route("/api/events", get(events))
        .route("/healthz", get(|| async { "ok" }))
        .route("/admin", get(|s| page(s, Path("admin.html".to_string()))))
        .route("/logos/{file}", get(logo))
        .route(
            "/settings",
            get(|s| page(s, Path("settings.html".to_string()))),
        )
        .route("/api/config", get(get_config).post(save_config))
        .route("/api/errors", get(errors))
        .route("/api/errors/{id}/{action}", post(error_action))
        .route("/api/ingest", post(ingest))
        .route("/api/checkin/{name}", post(checkin))
        .route(
            "/api/caretaker/ask",
            post(ask).layer(DefaultBodyLimit::max(ASK_BODY_LIMIT)),
        )
        .route("/api/caretaker/incidents", get(incidents))
        .route("/api/caretaker/incidents/{id}", get(incident_detail))
        .route("/api/caretaker/incidents/{id}/done", post(incident_done))
        .route("/api/caretaker/summary", get(summary))
        .with_state(app)
}

/// The running config, for the settings page.
async fn get_config(State(app): State<App>) -> Response {
    Json(serde_json::json!({
        "config": *app.hub.config(),
        "path": app.config_path.as_ref().map(|p| p.display().to_string()),
        "writable": app.config_path.is_some(),
        "panels": garrix_core::config::PANELS,
        "needs_token": app.token.is_some(),
    }))
    .into_response()
}

fn problems(status: StatusCode, list: Vec<String>) -> Response {
    (status, Json(serde_json::json!({ "problems": list }))).into_response()
}

/// Save a whole config from the settings page. The file watcher applies it within ~2 s,
/// exactly as if it had been edited by hand.
async fn save_config(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Result<Json<serde_json::Value>, axum::extract::rejection::JsonRejection>,
) -> Response {
    use garrix_core::config::Config;
    if let Err(r) = authorize(&app, peer, &headers) {
        return r;
    }
    let Some(path) = &app.config_path else {
        return problems(
            StatusCode::CONFLICT,
            vec!["demo mode: settings are read-only (run without --demo to save)".into()],
        );
    };
    let cfg: Config = match body.map(|Json(v)| serde_json::from_value::<Config>(v)) {
        Ok(Ok(c)) => c,
        Ok(Err(e)) => return problems(StatusCode::BAD_REQUEST, vec![e.to_string()]),
        Err(e) => return problems(StatusCode::BAD_REQUEST, vec![e.to_string()]),
    };
    let list = cfg.problems();
    if !list.is_empty() {
        return problems(StatusCode::BAD_REQUEST, list);
    }
    let restart = cfg.server.listen != app.hub.config().server.listen;
    match cfg.save(path) {
        Ok(()) => Json(serde_json::json!({
            "ok": true,
            "path": path.display().to_string(),
            "restart_needed": restart,
        }))
        .into_response(),
        Err(e) => problems(StatusCode::INTERNAL_SERVER_ERROR, vec![e.message]),
    }
}

/// Cached team logos. Only names Garrix made are served, and SVGs can't run script.
async fn logo(State(app): State<App>, Path(file): Path<String>) -> Response {
    use garrix_core::sports::logos;
    let Some(dir) = app.hub.logo_dir() else {
        return (StatusCode::NOT_FOUND, "no logos\n").into_response();
    };
    if !logos::is_safe_name(&file) {
        return (StatusCode::NOT_FOUND, "not found\n").into_response();
    }
    match tokio::fs::read(dir.join(&file)).await {
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, logos::content_type(&file)),
                (header::CACHE_CONTROL, "public, max-age=604800"),
                (
                    header::CONTENT_SECURITY_POLICY,
                    "default-src 'none'; style-src 'unsafe-inline'",
                ),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            bytes,
        )
            .into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "not found\n").into_response(),
    }
}

/// Compare without stopping at the first difference.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Writes need the token, or (with no token set) a request from this machine.
fn authorize(app: &App, peer: SocketAddr, headers: &HeaderMap) -> Result<(), Response> {
    match &app.token {
        Some(t) => {
            let given = headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer "))
                .unwrap_or("");
            if same(given.as_bytes(), t.as_bytes()) {
                Ok(())
            } else {
                Err((StatusCode::UNAUTHORIZED, "missing or wrong token\n").into_response())
            }
        }
        None if peer.ip().is_loopback() => Ok(()),
        None => Err((
            StatusCode::FORBIDDEN,
            "set GARRIX_TOKEN on the Garrix server to accept writes from other machines\n",
        )
            .into_response()),
    }
}

fn bad(msg: impl Into<String>) -> Response {
    (StatusCode::BAD_REQUEST, format!("{}\n", msg.into())).into_response()
}

#[derive(Deserialize)]
struct ErrorsQuery {
    #[serde(default)]
    all: bool,
    limit: Option<usize>,
}

async fn errors(State(app): State<App>, Query(q): Query<ErrorsQuery>) -> impl IntoResponse {
    Json(app.hub.groups(q.all, q.limit.unwrap_or(200).min(2000)))
}

async fn error_action(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path((id, action)): Path<(i64, String)>,
) -> Response {
    if let Err(r) = authorize(&app, peer, &headers) {
        return r;
    }
    let state = match action.as_str() {
        "ack" => GroupState::Seen,
        "mute" => GroupState::Muted,
        "unmute" => GroupState::New,
        _ => return bad("action must be ack, mute or unmute"),
    };
    if app.hub.set_group_state(id, state) {
        (StatusCode::OK, "ok\n").into_response()
    } else {
        (StatusCode::NOT_FOUND, "no such error group\n").into_response()
    }
}

#[derive(Deserialize)]
struct IncidentsQuery {
    days: Option<u64>,
    limit: Option<usize>,
}

fn store_failed(e: impl std::fmt::Display) -> Response {
    tracing::error!("caretaker records: {e}");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "could not read the caretaker's records\n",
    )
        .into_response()
}

async fn incidents(State(app): State<App>, Query(q): Query<IncidentsQuery>) -> Response {
    let days = q.days.unwrap_or(7);
    if !(1..=90).contains(&days) {
        return bad("days must be between 1 and 90");
    }
    let limit = q.limit.unwrap_or(50);
    if limit > 500 {
        return bad("limit must be at most 500");
    }
    let since = now_unix().saturating_sub(days * 86400);
    let found = app.hub.store().incidents(since, limit);
    match found {
        Ok(list) => Json(list).into_response(),
        Err(e) => store_failed(e),
    }
}

async fn incident_detail(State(app): State<App>, Path(id): Path<i64>) -> Response {
    let found = {
        let st = app.hub.store();
        st.incident(id)
            .and_then(|i| st.actions_for(id).map(|a| (i, a)))
    };
    match found {
        Ok((Some(incident), actions)) => {
            Json(serde_json::json!({ "incident": incident, "actions": actions })).into_response()
        }
        Ok((None, _)) => (StatusCode::NOT_FOUND, "no such incident\n").into_response(),
        Err(e) => store_failed(e),
    }
}

async fn incident_done(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if let Err(r) = authorize(&app, peer, &headers) {
        return r;
    }
    let result = {
        let mut st = app.hub.store();
        match st.incident(id) {
            Ok(None) => Ok(None),
            Ok(Some(_)) => st.mark_done(id, now_unix()).map(Some),
            Err(e) => Err(e),
        }
    };
    match result {
        Ok(None) => (StatusCode::NOT_FOUND, "no such incident\n").into_response(),
        Ok(Some(false)) => (
            StatusCode::CONFLICT,
            "that incident is still open or already done\n",
        )
            .into_response(),
        Ok(Some(true)) => {
            app.hub.refresh_caretaker();
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => store_failed(e),
    }
}

async fn summary(State(app): State<App>) -> Response {
    let now = now_unix();
    let read = {
        let st = app.hub.store();
        st.outcome_counts(now.saturating_sub(86400)).and_then(|c| {
            st.waiting_on_owner(now.saturating_sub(CARETAKER_DAYS * 86400))
                .map(|w| (c, w))
        })
    };
    match read {
        Ok((counts, waiting)) => {
            let lines: Vec<_> = waiting.iter().map(incident_line).collect();
            Json(serde_json::json!({
                "text": daily_text(&counts, lines.len()),
                "waiting": lines,
            }))
            .into_response()
        }
        Err(e) => store_failed(e),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IngestBody {
    host: String,
    source: String,
    message: String,
    #[serde(default)]
    level: Option<String>,
}

/// Errors from scripts and apps that don't log to journald.
async fn ingest(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Result<Json<IngestBody>, axum::extract::rejection::JsonRejection>,
) -> Response {
    if let Err(r) = authorize(&app, peer, &headers) {
        return r;
    }
    let Json(b) = match body {
        Ok(b) => b,
        Err(e) => {
            return bad(format!(
                "expected JSON {{host, source, message, level?}}: {e}"
            ));
        }
    };
    let level = match b.level.as_deref() {
        None => Level::Error,
        Some(l) => match Level::parse(l) {
            Some(l) => l,
            None => return bad("level must be critical, error or warning"),
        },
    };
    let (host, source, message) = (b.host.trim(), b.source.trim(), b.message.trim());
    if host.is_empty() || source.is_empty() || message.is_empty() {
        return bad("host, source and message must not be empty");
    }
    if host.len() > 255 || source.len() > 255 || message.len() > 8192 {
        return bad("too long (host and source 255, message 8192)");
    }
    let ev = ErrorEvent {
        host: host.into(),
        source: source.into(),
        level,
        message: message.into(),
        at: now_unix(),
    };
    match app.hub.record_error(&ev) {
        Some(_) => (StatusCode::ACCEPTED, "ok\n").into_response(),
        None => (StatusCode::INTERNAL_SERVER_ERROR, "error store failed\n").into_response(),
    }
}

#[derive(Deserialize)]
struct CheckinQuery {
    #[serde(default)]
    status: Option<String>,
}

/// `POST /api/checkin/<job>` (or `?status=fail`, with an optional message as the body).
async fn checkin(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Query(q): Query<CheckinQuery>,
    body: String,
) -> Response {
    if let Err(r) = authorize(&app, peer, &headers) {
        return r;
    }
    let ok = match q.status.as_deref() {
        None | Some("ok") => true,
        Some("fail") => false,
        Some(_) => return bad("status must be ok or fail"),
    };
    let msg: String = body.chars().take(2000).collect();
    match app.hub.checkin(&name, ok, Some(&msg)) {
        Ok(()) => (StatusCode::OK, "ok\n").into_response(),
        Err(CheckinError::UnknownJob) => (
            StatusCode::NOT_FOUND,
            format!("no [[checkin]] named \"{name}\" in garrix.toml\n"),
        )
            .into_response(),
        Err(CheckinError::Store(e)) => {
            (StatusCode::INTERNAL_SERVER_ERROR, format!("{e}\n")).into_response()
        }
    }
}

/// The most messages one chat request may carry.
pub const ASK_MAX_MESSAGES: usize = 12;
/// The longest one message may be, in characters.
pub const ASK_MAX_CHARS: usize = 4000;
/// Most bytes of an ask request body.
const ASK_BODY_LIMIT: usize = 256 * 1024;
const CARETAKER_OFF: &str = "the caretaker is off ([caretaker] enabled = false)";
const CARETAKER_BUSY: &str = "the caretaker is busy, try again in a minute";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AskBody {
    messages: Vec<AskMessage>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AskMessage {
    role: String,
    content: String,
}

/// The conversation so far, or the one rule it breaks.
fn ask_history(b: AskBody) -> Result<Vec<Message>, &'static str> {
    if b.messages.len() > ASK_MAX_MESSAGES {
        return Err("at most 12 messages");
    }
    if b.messages.last().is_none_or(|m| m.role != "user") {
        return Err("the last message must be from the user");
    }
    b.messages
        .into_iter()
        .map(|m| {
            if m.content.chars().count() > ASK_MAX_CHARS {
                return Err("each message is at most 4000 characters");
            }
            match m.role.as_str() {
                "user" => Ok(Message::user(m.content)),
                "assistant" => Ok(Message::assistant(m.content)),
                _ => Err("role must be user or assistant"),
            }
        })
        .collect()
}

fn chat_event(ev: &ChatEvent) -> Event {
    let (name, data) = match ev {
        ChatEvent::Tool { tool, host } => {
            ("tool", serde_json::json!({ "tool": tool, "host": host }))
        }
        ChatEvent::Text(delta) => ("text", serde_json::json!({ "delta": delta })),
        ChatEvent::Done => ("done", serde_json::json!({})),
        ChatEvent::Error(message) => ("error", serde_json::json!({ "message": message })),
        ChatEvent::Fix { line, ok } => ("fix", serde_json::json!({ "line": line, "ok": ok })),
    };
    Event::default().event(name).data(data.to_string())
}

/// Ask the caretaker: the answer streams back as `tool`, `fix`, `text`, then `done` or
/// `error`.
/// One conversation at a time; the next waits up to [`Hub::model_wait`].
async fn ask(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Result<Json<AskBody>, JsonRejection>,
) -> Response {
    if let Err(r) = authorize(&app, peer, &headers) {
        return r;
    }
    let cfg = app.hub.config();
    if !cfg.caretaker.enabled {
        return (StatusCode::CONFLICT, format!("{CARETAKER_OFF}\n")).into_response();
    }
    let history = match body {
        Ok(Json(b)) => match ask_history(b) {
            Ok(h) => h,
            Err(rule) => return bad(rule),
        },
        Err(JsonRejection::BytesRejection(BytesRejection::FailedToBufferBody(
            FailedToBufferBody::LengthLimitError(_),
        ))) => {
            return (StatusCode::PAYLOAD_TOO_LARGE, "the request is too large\n").into_response();
        }
        Err(e) => {
            return bad(format!(
                "expected JSON {{messages: [{{role, content}}]}}: {e}"
            ));
        }
    };
    let gate = app.hub.model_gate();
    // while this waits, background investigations leave the model to the chat
    let waiting = app.hub.foreground();
    let got = tokio::time::timeout(app.hub.model_wait(), gate.acquire_owned()).await;
    drop(waiting);
    let Ok(Ok(permit)) = got else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("{CARETAKER_BUSY}\n"),
        )
            .into_response();
    };
    let (tx, rx) = mpsc::channel(64);
    let hub = app.hub.clone();
    tokio::spawn(async move {
        // held until the chat ends, including when the client leaves
        let _permit = permit;
        let model = model_for(&hub);
        let tools = HubToolbox::for_hub(hub).logging(ActionMode::Chat, None);
        run_chat(
            &model,
            &tools,
            &schemas(&cfg),
            system_message(&cfg, now_unix(), cfg.caretaker.fixes),
            history,
            Limits::from_config(&cfg.caretaker),
            &tx,
        )
        .await;
    });
    // ends after `done` or `error`; dropping the receiver is what stops the chat
    let stream = futures_util::stream::unfold(Some(rx), |rx| async move {
        let mut rx = rx?;
        let ev = rx.recv().await?;
        let last = matches!(ev, ChatEvent::Done | ChatEvent::Error(_));
        Some((Ok::<_, Infallible>(chat_event(&ev)), (!last).then_some(rx)))
    });
    Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response()
}

async fn state(State(app): State<App>) -> impl IntoResponse {
    Json(app.hub.snapshot())
}

/// How often `/api/events` sends a `ping` with the server's clock, so the page can tell
/// "nothing changed" from "garrix is gone".
pub const PING_EVERY: Duration = Duration::from_secs(10);

/// Sends the whole state once on connect and again after every change, plus a `ping`
/// every [`PING_EVERY`].
async fn events(State(app): State<App>) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let hub = app.hub.clone();
    let states = WatchStream::new(app.hub.subscribe()).map(move |_| {
        let json = serde_json::to_string(&hub.snapshot()).unwrap_or_else(|_| "{}".into());
        Ok(Event::default().event("state").data(json))
    });
    let mut every = tokio::time::interval(PING_EVERY);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let pings = IntervalStream::new(every)
        .skip(1)
        .map(|_| Ok(Event::default().event("ping").data(now_unix().to_string())));
    Sse::new(futures_util::stream::select(states, pings))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}

async fn page(State(app): State<App>, Path(file): Path<String>) -> Response {
    let Some(&(name, mime, built_in)) = EMBEDDED.iter().find(|(n, _, _)| *n == file) else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };
    let body = match &app.web_dir {
        // only names from EMBEDDED reach here, so no path traversal
        Some(dir) => match tokio::fs::read_to_string(dir.join(name)).await {
            Ok(b) => b,
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("{}: {e}", dir.join(name).display()),
                )
                    .into_response();
            }
        },
        None => built_in.to_string(),
    };
    (
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(token: Option<&str>) -> App {
        App {
            hub: Hub::new(Default::default(), true),
            web_dir: None,
            token: token.map(str::to_string),
            config_path: None,
        }
    }

    #[test]
    fn no_token_means_this_machine_only() {
        let h = HeaderMap::new();
        assert!(authorize(&app(None), "127.0.0.1:5000".parse().unwrap(), &h).is_ok());
        assert!(authorize(&app(None), "[::1]:5000".parse().unwrap(), &h).is_ok());
        let r = authorize(&app(None), "192.168.1.20:5000".parse().unwrap(), &h).unwrap_err();
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn token_applies_to_every_peer() {
        let mut h = HeaderMap::new();
        let lan: SocketAddr = "192.168.1.20:5000".parse().unwrap();
        assert!(authorize(&app(Some("t")), "127.0.0.1:1".parse().unwrap(), &h).is_err());
        h.insert(header::AUTHORIZATION, "Bearer t".parse().unwrap());
        assert!(authorize(&app(Some("t")), lan, &h).is_ok());
    }

    #[test]
    fn same_compares_whole_strings() {
        assert!(same(b"abc", b"abc"));
        assert!(!same(b"abc", b"abd"));
        assert!(!same(b"abc", b"ab"));
    }
}
