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
    serve(hub, web_dir, None).await
}

async fn serve(
    hub: std::sync::Arc<Hub>,
    web_dir: Option<std::path::PathBuf>,
    token: Option<String>,
) -> String {
    serve_with(hub, web_dir, token, None).await
}

async fn serve_with(
    hub: std::sync::Arc<Hub>,
    web_dir: Option<std::path::PathBuf>,
    token: Option<String>,
    config_path: Option<std::path::PathBuf>,
) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            l,
            router(App {
                hub,
                web_dir,
                token,
                config_path,
            })
            .into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
    });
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

fn with_checkin() -> std::sync::Arc<Hub> {
    let cfg: Config = toml::from_str(
        "[errors]\njournals = []\n[[checkin]]\nname = \"nightly-backup\"\nevery_hours = 24\nhost = \"nas\"\n",
    )
    .unwrap();
    Hub::new(cfg, false)
}

async fn state(base: &str) -> serde_json::Value {
    reqwest::get(format!("{base}/api/state"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn ingest_groups_and_ack_removes_from_wall() {
    let base = serve(with_checkin(), None, None).await;
    let c = reqwest::Client::new();
    for n in [1, 2, 3] {
        let r = c
            .post(format!("{base}/api/ingest"))
            .json(&serde_json::json!({"host": "rhel", "source": "backup.sh", "message": format!("rsync exit {n}")}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 202);
    }
    let v = state(&base).await;
    assert_eq!(v["errors"]["active_count"], 1);
    let g = &v["errors"]["active"][0];
    assert_eq!(g["count"], 3);
    assert_eq!(g["template"], "rsync exit #");
    assert_eq!(g["level"], "error");
    let id = g["id"].as_i64().unwrap();

    let r = c
        .post(format!("{base}/api/errors/{id}/ack"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(state(&base).await["errors"]["active_count"], 0);
    let all: serde_json::Value = reqwest::get(format!("{base}/api/errors?all=true"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(all[0]["state"], "seen");
    assert_eq!(
        c.post(format!("{base}/api/errors/999/ack"))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        c.post(format!("{base}/api/errors/{id}/explode"))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
}

#[tokio::test]
async fn ingest_rejects_bad_bodies() {
    let base = serve(with_checkin(), None, None).await;
    let c = reqwest::Client::new();
    let post = |body: serde_json::Value| c.post(format!("{base}/api/ingest")).json(&body).send();
    assert_eq!(
        post(serde_json::json!({"host": "a"}))
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        post(serde_json::json!({"host": "a", "source": "b", "message": "  "}))
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        post(serde_json::json!({"host": "a", "source": "b", "message": "m", "level": "meh"}))
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        post(serde_json::json!({"host": "a", "source": "b", "message": "m", "level": "critical"}))
            .await
            .unwrap()
            .status(),
        202
    );
}

#[tokio::test]
async fn checkin_ok_fail_and_unknown() {
    let base = serve(with_checkin(), None, None).await;
    let c = reqwest::Client::new();
    let r = c
        .post(format!("{base}/api/checkin/nightly-backup"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(state(&base).await["errors"]["active_count"], 0);
    let r = c
        .post(format!("{base}/api/checkin/nightly-backup?status=fail"))
        .body("disk full")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let v = state(&base).await;
    assert_eq!(
        v["errors"]["active"][0]["message"],
        "nightly-backup failed: disk full"
    );
    assert_eq!(v["errors"]["active"][0]["host"], "nas");
    let r = c
        .post(format!("{base}/api/checkin/nightly-bakup"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    assert!(r.text().await.unwrap().contains("nightly-bakup"));
}

#[tokio::test]
async fn token_is_required_when_set() {
    let base = serve(with_checkin(), None, Some("s3cret".into())).await;
    let c = reqwest::Client::new();
    let url = format!("{base}/api/checkin/nightly-backup");
    assert_eq!(c.post(&url).send().await.unwrap().status(), 401);
    assert_eq!(
        c.post(&url)
            .bearer_auth("wrong")
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        c.post(&url)
            .bearer_auth("s3cret")
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    // reading stays open
    assert_eq!(
        reqwest::get(format!("{base}/api/errors"))
            .await
            .unwrap()
            .status(),
        200
    );
}

#[tokio::test]
async fn admin_page_is_served() {
    let base = serve(with_checkin(), None, None).await;
    let body = reqwest::get(format!("{base}/admin"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(body.contains("<title>walldeck errors</title>"));
}

#[tokio::test]
async fn logos_only_serve_safe_names() {
    let hub = with_checkin();
    let dir = std::env::temp_dir().join(format!("walldeck-logos-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("0123456789abcdef.svg"), "<svg/>").unwrap();
    std::fs::write(dir.join("secret.txt"), "no").unwrap();
    hub.set_logo_dir(dir);
    let base = serve(hub, None, None).await;
    let r = reqwest::get(format!("{base}/logos/0123456789abcdef.svg"))
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["content-type"], "image/svg+xml");
    assert!(
        r.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .starts_with("default-src 'none'")
    );
    assert_eq!(
        reqwest::get(format!("{base}/logos/secret.txt"))
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        reqwest::get(format!("{base}/logos/..%2Fsecret.txt"))
            .await
            .unwrap()
            .status(),
        404
    );
}

fn temp_config(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("walldeck-settings-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join("walldeck.toml");
    std::fs::write(&p, "[display]\ntitle = \"Before\"\n").unwrap();
    p
}

#[tokio::test]
async fn settings_read_and_save() {
    let path = temp_config("save");
    let hub = Hub::new(Config::load(&path).unwrap(), false);
    let base = serve_with(hub, None, None, Some(path.clone())).await;
    let got: serde_json::Value = reqwest::get(format!("{base}/api/config"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(got["writable"], true);
    assert_eq!(got["config"]["display"]["title"], "Before");
    assert_eq!(got["panels"][0], "servers");

    let mut cfg = got["config"].clone();
    cfg["display"]["title"] = "After".into();
    cfg["display"]["scale"] = 1.25.into();
    cfg["host"] = serde_json::json!([{"name": "pi", "metrics": "local", "ping": true, "tcp": [22], "http": []}]);
    let c = reqwest::Client::new();
    let r = c
        .post(format!("{base}/api/config"))
        .json(&cfg)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let saved = Config::load(&path).unwrap();
    assert_eq!(saved.display.title, "After");
    assert_eq!(saved.display.scale, 1.25);
    assert_eq!(saved.hosts[0].name, "pi");
    assert!(
        path.with_extension("toml.bak").exists(),
        "previous file backed up"
    );

    // a bad value is refused with reasons, and the file is left alone
    cfg["display"]["servers_width"] = 99.into();
    cfg["nonsense"] = 1.into();
    let r = c
        .post(format!("{base}/api/config"))
        .json(&cfg)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
    let body: serde_json::Value = r.json().await.unwrap();
    assert!(
        body["problems"][0].as_str().unwrap().contains("nonsense"),
        "{body}"
    );
    cfg.as_object_mut().unwrap().remove("nonsense");
    let r = c
        .post(format!("{base}/api/config"))
        .json(&cfg)
        .send()
        .await
        .unwrap();
    let body: serde_json::Value = r.json().await.unwrap();
    assert!(
        body["problems"][0]
            .as_str()
            .unwrap()
            .contains("servers_width"),
        "{body}"
    );
    assert_eq!(Config::load(&path).unwrap().display.servers_width, 63);
}

#[tokio::test]
async fn settings_need_the_token_and_demo_is_read_only() {
    let path = temp_config("auth");
    let hub = Hub::new(Config::load(&path).unwrap(), false);
    let base = serve_with(hub, None, Some("t0k".into()), Some(path.clone())).await;
    let cfg = serde_json::to_value(Config::default()).unwrap();
    let c = reqwest::Client::new();
    assert_eq!(
        c.post(format!("{base}/api/config"))
            .json(&cfg)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        c.post(format!("{base}/api/config"))
            .bearer_auth("t0k")
            .json(&cfg)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    let demo = start(None).await;
    let got: serde_json::Value = reqwest::get(format!("{demo}/api/config"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(got["writable"], false);
    assert_eq!(
        c.post(format!("{demo}/api/config"))
            .json(&cfg)
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    let page = reqwest::get(format!("{demo}/settings"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(page.contains("<title>walldeck settings</title>"));
}
