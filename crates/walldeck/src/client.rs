// SPDX-License-Identifier: GPL-3.0-or-later
//! `walldeck errors` / `ack` / `mute` / `unmute` / `ask`: talk to a running walldeck (on the Pi
//! or here).
use anyhow::{Context, bail};
use futures_util::StreamExt;
use std::io::Write;
use walldeck_core::errors::store::{Group, GroupState};
use walldeck_core::state::now_unix;

pub struct Client {
    pub url: String,
    pub token: Option<String>,
    http: reqwest::Client,
}

impl Client {
    pub fn new(url: String, token: Option<String>) -> Client {
        Client {
            url: url.trim_end_matches('/').to_string(),
            token: token.filter(|t| !t.is_empty()),
            http: reqwest::Client::new(),
        }
    }

    pub async fn groups(&self, all: bool) -> anyhow::Result<Vec<Group>> {
        let r = self
            .http
            .get(format!("{}/api/errors?all={all}", self.url))
            .send()
            .await
            .with_context(|| format!("can't reach walldeck at {}", self.url))?;
        if !r.status().is_success() {
            bail!(
                "{}: {}",
                r.status(),
                r.text().await.unwrap_or_default().trim()
            );
        }
        Ok(r.json().await?)
    }

    pub async fn action(&self, id: i64, action: &str) -> anyhow::Result<()> {
        let mut req = self
            .http
            .post(format!("{}/api/errors/{id}/{action}", self.url));
        if let Some(t) = &self.token {
            req = req.bearer_auth(t);
        }
        let r = req
            .send()
            .await
            .with_context(|| format!("can't reach walldeck at {}", self.url))?;
        if !r.status().is_success() {
            bail!("{}", r.text().await.unwrap_or_default().trim());
        }
        Ok(())
    }

    /// `walldeck ask`: the answer goes to stdout as it arrives, tool calls to stderr.
    pub async fn ask(&self, question: &str) -> anyhow::Result<()> {
        let body = serde_json::json!({
            "messages": [{ "role": "user", "content": question }],
        });
        let mut req = self
            .http
            .post(format!("{}/api/caretaker/ask", self.url))
            .json(&body);
        if let Some(t) = &self.token {
            req = req.bearer_auth(t);
        }
        let r = req
            .send()
            .await
            .with_context(|| format!("can't reach walldeck at {}", self.url))?;
        if !r.status().is_success() {
            bail!("{}", r.text().await.unwrap_or_default().trim());
        }
        let mut out = std::io::stdout();
        // whether the answer so far ends mid-line, so the next message starts on its own line
        let mut open_line = false;
        let mut bytes: Vec<u8> = Vec::new();
        let mut text = String::new();
        let mut stream = r.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.context("the connection to walldeck broke")?;
            bytes.extend_from_slice(&chunk);
            // decode only whole UTF-8 sequences; the rest waits for the next chunk
            let valid = match std::str::from_utf8(&bytes) {
                Ok(s) => s.len(),
                Err(e) => e.valid_up_to(),
            };
            text.push_str(std::str::from_utf8(&bytes[..valid]).unwrap_or_default());
            bytes.drain(..valid);
            let (events, rest) = parse_sse(&text);
            text = rest;
            for (name, data) in events {
                let v: serde_json::Value = serde_json::from_str(&data).unwrap_or_default();
                match name.as_str() {
                    "text" => {
                        let delta = v["delta"].as_str().unwrap_or_default();
                        if !delta.is_empty() {
                            open_line = !delta.ends_with('\n');
                            out.write_all(delta.as_bytes())?;
                            out.flush()?;
                        }
                    }
                    "tool" => {
                        if open_line {
                            println!();
                            open_line = false;
                        }
                        let tool = v["tool"].as_str().unwrap_or("a tool");
                        match v["host"].as_str() {
                            Some(host) => eprintln!("· looking at {tool} on {host}"),
                            None => eprintln!("· looking at {tool}"),
                        }
                    }
                    "done" => {
                        if open_line {
                            println!();
                        }
                        return Ok(());
                    }
                    "error" => {
                        if open_line {
                            println!();
                        }
                        bail!(
                            "{}",
                            v["message"].as_str().unwrap_or("the caretaker failed")
                        );
                    }
                    _ => {}
                }
            }
        }
        if open_line {
            println!();
        }
        bail!("the connection to walldeck closed before the answer finished")
    }
}

/// Splits Server-Sent Events: the complete events in `buf` as (name, data), and what is left
/// of a partial one. Comments (keep-alives) are skipped; several `data` lines join with `\n`.
pub fn parse_sse(buf: &str) -> (Vec<(String, String)>, String) {
    let buf = buf.replace("\r\n", "\n");
    let mut events = Vec::new();
    let mut rest = buf.as_str();
    while let Some(end) = rest.find("\n\n") {
        let block = &rest[..end];
        rest = &rest[end + 2..];
        let mut name = None;
        let mut data: Option<String> = None;
        for line in block.lines() {
            let (field, value) = line.split_once(':').unwrap_or((line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            match field {
                "event" => name = Some(value.to_string()),
                "data" => match &mut data {
                    Some(d) => {
                        d.push('\n');
                        d.push_str(value);
                    }
                    None => data = Some(value.to_string()),
                },
                _ => {}
            }
        }
        if let Some(data) = data {
            events.push((name.unwrap_or_else(|| "message".into()), data));
        }
    }
    (events, rest.to_string())
}

fn ago(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m", secs / 60),
        3600..86400 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86400),
    }
}

/// One line per group, newest first, for a terminal.
pub fn table(groups: &[Group]) -> String {
    if groups.is_empty() {
        return "No error groups.\n".into();
    }
    let now = now_unix();
    let mut out = format!(
        "{:>5}  {:<5}  {:<8}  {:>6}  {:>5}  {:<16}  {:<22}  message\n",
        "id", "state", "level", "count", "last", "host", "source"
    );
    for g in groups {
        let state = match g.state {
            GroupState::New => "new",
            GroupState::Seen => "seen",
            GroupState::Muted => "muted",
        };
        let mut msg: String = g.message.chars().take(100).collect();
        if g.message.chars().count() > 100 {
            msg.push('…');
        }
        out.push_str(&format!(
            "{:>5}  {:<5}  {:<8}  {:>6}  {:>5}  {:<16}  {:<22}  {}\n",
            g.id,
            state,
            g.level.as_str(),
            g.count,
            ago(now.saturating_sub(g.last_seen)),
            truncate(&g.host, 16),
            truncate(&g.source, 22),
            msg
        ));
    }
    out
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(n - 1).collect();
        t.push('…');
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_lines_parse() {
        let (evs, rest) = parse_sse(
            "event: text\ndata: {\"delta\":\"Hi\"}\n\n:keep-alive\n\nevent: tool\r\ndata: {\"tool\":\"x\"}\r\n\r\nevent: done\ndata: {",
        );
        assert_eq!(
            evs,
            vec![
                ("text".to_string(), "{\"delta\":\"Hi\"}".to_string()),
                ("tool".to_string(), "{\"tool\":\"x\"}".to_string()),
            ]
        );
        assert_eq!(rest, "event: done\ndata: {");
        let (evs, rest) = parse_sse(&format!("{rest}}}\n\n"));
        assert_eq!(evs, vec![("done".to_string(), "{}".to_string())]);
        assert_eq!(rest, "");
        let (evs, rest) = parse_sse("data: a\ndata: b\n\n");
        assert_eq!(evs, vec![("message".to_string(), "a\nb".to_string())]);
        assert_eq!(rest, "");
    }

    #[test]
    fn table_shape() {
        let g = Group {
            id: 7,
            host: "rhel-server".into(),
            source: "php-fpm.service".into(),
            level: walldeck_core::errors::Level::Error,
            template: "x".into(),
            message: "child exited".into(),
            samples: vec![],
            count: 36,
            first_seen: 0,
            last_seen: now_unix() - 120,
            state: GroupState::New,
            acked_at: None,
        };
        let t = table(std::slice::from_ref(&g));
        let line = t.lines().nth(1).unwrap();
        assert!(line.contains("    7  new    error"), "{line}");
        assert!(line.contains("36     2m  rhel-server"), "{line}");
        assert!(line.ends_with("child exited"));
        let back: Group = serde_json::from_value(serde_json::to_value(&g).unwrap()).unwrap();
        assert_eq!(back, g, "the CLI reads back exactly what the API sends");
        assert_eq!(table(&[]), "No error groups.\n");
    }
}
