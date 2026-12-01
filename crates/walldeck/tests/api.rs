// SPDX-License-Identifier: GPL-3.0-or-later
//! Starts the real router on a random port with demo data and talks to it over HTTP.
use std::time::Duration;
use walldeck::server::{App, router};
use walldeck_core::config::Config;
use walldeck_core::{demo, hub::Hub};

async fn start(web_dir: Option<std::path::PathBuf>) -> String {
    let sc = demo::Scenario::Mixed;
    let hub = Hub::new(demo::config(Config::default(), sc), true);
    demo::tick(&hub, sc, 0.0);
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, router(App { hub, web_dir })).await });
    format!("http://{addr}")
}

#[tokio::test]
async fn state_json() {
    let base = start(None).await;
    let v: serde_json::Value = reqwest::get(format!("{base}/api/state"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["demo"], true);
    assert_eq!(v["overall"], "down");
    assert_eq!(v["hosts"].as_array().unwrap().len(), 5);
    assert!(v["sources"]["checks:pi-manager"]["last_ok"].is_u64());
    assert!(
        v["hosts"][0].get("last_snapshot").is_none(),
        "internal field stays private"
    );
}

#[tokio::test]
async fn events_send_state_on_connect() {
    let base = start(None).await;
    let mut r = reqwest::get(format!("{base}/api/events")).await.unwrap();
    assert_eq!(
        r.headers()["content-type"].to_str().unwrap(),
        "text/event-stream"
    );
    let chunk = tokio::time::timeout(Duration::from_secs(5), r.chunk())
        .await
        .expect("an event within 5 s")
        .unwrap()
        .unwrap();
    let text = String::from_utf8_lossy(&chunk);
    assert!(text.starts_with("event: state\ndata: {"), "{text}");
}

#[tokio::test]
async fn page_built_in_and_from_disk() {
    let base = start(None).await;
    let r = reqwest::get(format!("{base}/tv/")).await.unwrap();
    assert_eq!(r.status(), 200);
    assert!(r.text().await.unwrap().contains("<title>walldeck</title>"));
    let r = reqwest::get(format!("{base}/tv/app.js")).await.unwrap();
    assert!(
        r.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/javascript")
    );
    assert_eq!(
        reqwest::get(format!("{base}/tv/secret.txt"))
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        reqwest::get(format!("{base}/tv/..%2FCargo.toml"))
            .await
            .unwrap()
            .status(),
        404
    );

    let dir = std::env::temp_dir().join(format!("walldeck-web-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("index.html"), "edited on disk").unwrap();
    let base = start(Some(dir)).await;
    let body = reqwest::get(format!("{base}/tv/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(body, "edited on disk");
}
