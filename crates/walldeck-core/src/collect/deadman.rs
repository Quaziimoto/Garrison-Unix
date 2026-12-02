// SPDX-License-Identifier: GPL-3.0-or-later
//! Pinging an outside check (healthchecks.io, an Uptime Kuma push monitor) while walldeck
//! runs. When the pings stop, that service tells you: the wall can't report its own death.
use crate::hub::Hub;
use crate::state::now_unix;
use std::sync::Arc;
use std::time::Duration;

pub async fn follow_deadman(hub: Arc<Hub>, url: String) {
    let client = super::api_client();
    let host = url
        .split("://")
        .nth(1)
        .and_then(|r| r.split('/').next())
        .unwrap_or(&url)
        .to_string();
    loop {
        let every = hub.config().deadman.every_seconds;
        let res = match client
            .get(&url)
            .timeout(Duration::from_secs(10))
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => Ok(()),
            Ok(r) => Err(format!("{host} answered HTTP {}", r.status().as_u16())),
            Err(e) => Err(format!(
                "can't reach {host}: {}",
                crate::checks::short_error(&e)
            )),
        };
        if let Err(e) = &res {
            tracing::warn!("dead-man ping: {e}");
        }
        let now = now_unix();
        hub.update(|s| {
            if let Some(src) = s.sources.get_mut("deadman") {
                src.record(now, res);
            }
        });
        tokio::time::sleep(Duration::from_secs(every)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn pings_and_reports_a_failing_check() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let h2 = hits.clone();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = l.accept().await.unwrap();
                let n = h2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let status = if n == 0 { "200 OK" } else { "500 Oops" };
                let _ = s
                    .write_all(
                        format!(
                            "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        )
                        .as_bytes(),
                    )
                    .await;
            }
        });
        let url = format!("http://127.0.0.1:{port}/ping/abc");
        let cfg: crate::config::Config =
            toml::from_str(&format!("[deadman]\nurl = \"{url}\"\nevery_seconds = 30\n")).unwrap();
        let hub = Hub::new(cfg, false);
        let task = tokio::spawn(follow_deadman(hub.clone(), url));
        for _ in 0..50 {
            if hub.snapshot().sources["deadman"].last_ok.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(hub.snapshot().sources["deadman"].last_ok.is_some());
        assert_eq!(
            hits.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "one ping, then it waits"
        );
        task.abort();
        // the next round (forced by restarting) meets a 500
        let task = tokio::spawn(follow_deadman(
            hub.clone(),
            format!("http://127.0.0.1:{port}/ping/abc"),
        ));
        for _ in 0..50 {
            if hub.snapshot().sources["deadman"].last_error.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(
            hub.snapshot().sources["deadman"].last_error.as_deref(),
            Some("127.0.0.1:".to_string() + &port.to_string() + " answered HTTP 500").as_deref()
        );
        task.abort();
    }
}
