// SPDX-License-Identifier: GPL-3.0-or-later
//! Up/down checks: ping, TCP connect, HTTP status.
use serde::Serialize;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CheckResult {
    /// "ping", "tcp 22", "http https://x/".
    pub name: String,
    pub ok: bool,
    pub latency_ms: Option<f64>,
    /// Why it failed, or a short note.
    pub detail: Option<String>,
}

impl CheckResult {
    fn ok(name: String, ms: f64) -> Self {
        CheckResult {
            name,
            ok: true,
            latency_ms: Some(ms),
            detail: None,
        }
    }
    fn fail(name: String, why: impl Into<String>) -> Self {
        CheckResult {
            name,
            ok: false,
            latency_ms: None,
            detail: Some(why.into()),
        }
    }
}

/// Round-trip time from `ping` output ("time=0.045 ms" or "time<1 ms").
pub fn parse_ping_ms(out: &str) -> Option<f64> {
    let i = out
        .find("time=")
        .map(|i| i + 5)
        .or_else(|| out.find("time<").map(|i| i + 5))?;
    let num: String = out[i..]
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    num.parse().ok()
}

/// One ICMP echo through the system `ping` (unprivileged on Fedora, Arch, RHEL and Pi OS).
pub async fn ping(address: &str, timeout: Duration) -> CheckResult {
    let secs = timeout.as_secs().max(1).to_string();
    let mut cmd = tokio::process::Command::new("ping");
    cmd.args(["-c", "1", "-n", "-W", &secs, "--", address])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let name = "ping".to_string();
    match tokio::time::timeout(timeout + Duration::from_secs(1), cmd.output()).await {
        Err(_) => CheckResult::fail(name, "timed out"),
        Ok(Err(e)) => CheckResult::fail(name, format!("can't run ping: {e}")),
        Ok(Ok(o)) if o.status.success() => {
            let ms = parse_ping_ms(&String::from_utf8_lossy(&o.stdout)).unwrap_or(0.0);
            CheckResult::ok(name, ms)
        }
        Ok(Ok(o)) => {
            let err = String::from_utf8_lossy(&o.stderr);
            let why = err.lines().next().unwrap_or("").trim();
            CheckResult::fail(name, if why.is_empty() { "no reply" } else { why })
        }
    }
}

pub async fn tcp(address: &str, port: u16, timeout: Duration) -> CheckResult {
    let name = format!("tcp {port}");
    let start = Instant::now();
    match tokio::time::timeout(timeout, tokio::net::TcpStream::connect((address, port))).await {
        Err(_) => CheckResult::fail(name, "timed out"),
        Ok(Err(e)) => CheckResult::fail(name, io_message(&e)),
        Ok(Ok(_)) => CheckResult::ok(name, start.elapsed().as_secs_f64() * 1000.0),
    }
}

pub async fn http(client: &reqwest::Client, url: &str, timeout: Duration) -> CheckResult {
    let name = format!("http {url}");
    let start = Instant::now();
    match client.get(url).timeout(timeout).send().await {
        Err(e) if e.is_timeout() => CheckResult::fail(name, "timed out"),
        Err(e) => CheckResult::fail(name, short_error(&e)),
        Ok(r) if r.status().is_success() || r.status().is_redirection() => {
            CheckResult::ok(name, start.elapsed().as_secs_f64() * 1000.0)
        }
        Ok(r) => CheckResult::fail(name, format!("HTTP {}", r.status().as_u16())),
    }
}

/// "Connection refused" rather than "Connection refused (os error 111)".
fn io_message(e: &std::io::Error) -> String {
    let s = e.to_string();
    match s.find(" (os error ") {
        Some(i) => s[..i].to_string(),
        None => s,
    }
}

/// reqwest errors nest their cause; the innermost one is the readable part.
pub fn short_error(e: &(dyn std::error::Error + 'static)) -> String {
    let mut cur = e;
    while let Some(next) = cur.source() {
        cur = next;
    }
    cur.to_string()
}

/// A client for checks: no redirects followed, so a 3xx counts as alive.
pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("walldeck/", env!("CARGO_PKG_VERSION")))
        .build()
        .expect("http client")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ping_ms_parses() {
        let linux = "64 bytes from 127.0.0.1: icmp_seq=1 ttl=64 time=0.045 ms\n";
        assert_eq!(parse_ping_ms(linux), Some(0.045));
        assert_eq!(parse_ping_ms("... time<1 ms"), Some(1.0));
        assert_eq!(parse_ping_ms("nothing"), None);
    }

    #[tokio::test]
    async fn tcp_open_and_closed() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let r = tcp("127.0.0.1", port, Duration::from_secs(2)).await;
        assert!(r.ok, "{r:?}");
        drop(l);
        let r = tcp("127.0.0.1", port, Duration::from_secs(2)).await;
        assert!(!r.ok);
        assert_eq!(r.name, format!("tcp {port}"));
        assert_eq!(r.detail.as_deref(), Some("Connection refused"));
    }

    #[tokio::test]
    async fn http_status_codes() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            for status in ["200 OK", "302 Found", "503 Service Unavailable"] {
                let (mut s, _) = l.accept().await.unwrap();
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 {status}\r\nLocation: /x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                s.write_all(resp.as_bytes()).await.unwrap();
            }
        });
        let c = http_client();
        let url = format!("http://127.0.0.1:{port}/");
        assert!(http(&c, &url, Duration::from_secs(2)).await.ok);
        assert!(http(&c, &url, Duration::from_secs(2)).await.ok);
        let r = http(&c, &url, Duration::from_secs(2)).await;
        assert_eq!(r.detail.as_deref(), Some("HTTP 503"));
    }
}
