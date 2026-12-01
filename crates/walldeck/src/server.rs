// SPDX-License-Identifier: GPL-3.0-or-later
//! HTTP: the JSON API, live updates over Server-Sent Events, and the TV page.
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures_util::{Stream, StreamExt};
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio_stream::wrappers::{IntervalStream, WatchStream};
use walldeck_core::hub::Hub;
use walldeck_core::state::now_unix;

#[derive(Clone)]
pub struct App {
    pub hub: Arc<Hub>,
    /// Serve the page from this folder instead of the copy built into the binary,
    /// so edits show on reload without rebuilding.
    pub web_dir: Option<PathBuf>,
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
        .with_state(app)
}

async fn state(State(app): State<App>) -> impl IntoResponse {
    Json(app.hub.snapshot())
}

/// How often `/api/events` sends a `ping` with the server's clock, so the page can tell
/// "nothing changed" from "walldeck is gone".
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
