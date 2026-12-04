// SPDX-License-Identifier: GPL-3.0-or-later
//! `garrix errors` / `ack` / `mute` / `unmute` / `ask`: talk to a running Garrix (on the Pi
//! or here).
use anyhow::{Context, bail};
use futures_util::StreamExt;
use garrix_core::caretaker::records::{Action, Incident, IncidentState, call_target, verdict};
use garrix_core::caretaker::runner::local_time;
use garrix_core::errors::store::{Group, GroupState};
use garrix_core::state::IncidentLine;
use garrix_core::state::now_unix;
use std::io::Write;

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
            .with_context(|| format!("can't reach Garrix at {}", self.url))?;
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
            .with_context(|| format!("can't reach Garrix at {}", self.url))?;
        if !r.status().is_success() {
            bail!("{}", r.text().await.unwrap_or_default().trim());
        }
        Ok(())
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&self, path: &str) -> anyhow::Result<T> {
        let r = self
            .http
            .get(format!("{}{path}", self.url))
            .send()
            .await
            .with_context(|| format!("can't reach Garrix at {}", self.url))?;
        if !r.status().is_success() {
            bail!("{}", r.text().await.unwrap_or_default().trim());
        }
        Ok(r.json().await?)
    }

    pub async fn incidents(&self, days: u64, limit: usize) -> anyhow::Result<Vec<Incident>> {
        self.get_json(&format!(
            "/api/caretaker/incidents?days={days}&limit={limit}"
        ))
        .await
    }

    pub async fn incident(&self, id: i64) -> anyhow::Result<(Incident, Vec<Action>)> {
        #[derive(serde::Deserialize)]
        struct Detail {
            incident: Incident,
            actions: Vec<Action>,
        }
        let d: Detail = self
            .get_json(&format!("/api/caretaker/incidents/{id}"))
            .await?;
        Ok((d.incident, d.actions))
    }

    /// The daily summary text and what waits on the owner.
    pub async fn summary(&self) -> anyhow::Result<(String, Vec<IncidentLine>)> {
        #[derive(serde::Deserialize)]
        struct Summary {
            text: String,
            waiting: Vec<IncidentLine>,
        }
        let s: Summary = self.get_json("/api/caretaker/summary").await?;
        Ok((s.text, s.waiting))
    }

    pub async fn incident_done(&self, id: i64) -> anyhow::Result<()> {
        let mut req = self
            .http
            .post(format!("{}/api/caretaker/incidents/{id}/done", self.url));
        if let Some(t) = &self.token {
            req = req.bearer_auth(t);
        }
        let r = req
            .send()
            .await
            .with_context(|| format!("can't reach Garrix at {}", self.url))?;
        if !r.status().is_success() {
            bail!("{}", r.text().await.unwrap_or_default().trim());
        }
        Ok(())
    }

    /// `garrix ask`: the answer goes to stdout as it arrives, tool calls to stderr.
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
            .with_context(|| format!("can't reach Garrix at {}", self.url))?;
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
            let chunk = chunk.context("the connection to Garrix broke")?;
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
                    "fix" => {
                        if open_line {
                            println!();
                            open_line = false;
                        }
                        eprintln!("{}", fix_note(&v));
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
        bail!("the connection to Garrix closed before the answer finished")
    }
}

/// How `garrix ask` shows a fix call: `· restarted nginx.service on rhel: ok`.
pub fn fix_note(v: &serde_json::Value) -> String {
    format!("· {}", v["line"].as_str().unwrap_or("a fix was called"))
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

/// One line per incident, newest first: id, age, host, outcome, first recap line.
pub fn incidents_table(list: &[Incident], days: u64) -> String {
    if list.is_empty() {
        return format!("No incidents in the last {days} days.\n");
    }
    let now = now_unix();
    let mut out = format!(
        "{:>5}  {:>5}  {:<16}  {:<10}  recap\n",
        "id", "when", "host", "outcome"
    );
    for i in list {
        let outcome = match (i.state, i.outcome) {
            (_, Some(o)) => o.as_str(),
            (IncidentState::Queued, None) => "queued",
            _ => "open",
        };
        let first = i
            .recap
            .as_deref()
            .unwrap_or("")
            .lines()
            .next()
            .unwrap_or("");
        let mut recap: String = first.chars().take(100).collect();
        if first.chars().count() > 100 {
            recap.push('…');
        }
        out.push_str(&format!(
            "{:>5}  {:>5}  {:<16}  {:<10}  {}\n",
            i.id,
            ago(now.saturating_sub(i.opened_at)),
            truncate(&i.host, 16),
            outcome,
            recap
        ));
    }
    out
}

/// The recaps of the newest closed incidents (the list is newest first), blank line apart.
pub fn recaps(list: &[Incident], n: usize) -> String {
    let texts: Vec<&str> = list
        .iter()
        .filter(|i| i.state == IncidentState::Closed)
        .filter_map(|i| i.recap.as_deref())
        .take(n)
        .collect();
    if texts.is_empty() {
        return "No incidents yet.\n".into();
    }
    format!("{}\n", texts.join("\n\n"))
}

/// How `garrix recap ID` labels the model's suggestion: log and error text from the
/// machines reaches the model and can steer it.
pub const SUGGESTION_LABEL: &str = "suggestion (from the model; check before running)";

/// One incident: its recap (the suggestion labelled as the model's), then one line per
/// tool call: `HH:MM tool unit on host: ok|refused|may have run|failed`.
pub fn recap_detail(inc: &Incident, actions: &[Action]) -> String {
    let mut out = match inc.recap.as_deref() {
        Some(r) => r
            .lines()
            .map(|l| match l.strip_prefix("Suggested: ") {
                Some(s) => format!("{SUGGESTION_LABEL}: {s}\n"),
                None => format!("{l}\n"),
            })
            .collect(),
        None => format!("Incident {} on {} is still open.\n", inc.id, inc.host),
    };
    for a in actions {
        let time = local_time(a.at)
            .map(|t| format!("{:02}:{:02}", t.hour, t.minute))
            .unwrap_or_else(|| "--:--".into());
        let what = call_target(&a.tool, a.host.as_deref(), &a.args);
        // only a refusal says so; unreachable hosts, errors and cancelled calls failed,
        // except a fix cancelled after it was sent, which may have run
        out.push_str(&format!("{time} {what}: {}\n", verdict(a)));
    }
    out
}

/// `garrix recap --day`: the summary text, then what waits on the owner.
pub fn day_summary(text: &str, waiting: &[IncidentLine]) -> String {
    let mut out = format!("{text}\n");
    for w in waiting {
        out.push_str(&format!(
            "{:>5}  {:<16}  {}\n",
            w.id,
            truncate(&w.host, 16),
            w.line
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

    fn incident(id: i64, state: IncidentState, recap: Option<&str>) -> Incident {
        Incident {
            id,
            host: "pi".into(),
            triggers: vec![],
            opened_at: now_unix() - 120,
            started_at: None,
            closed_at: None,
            state,
            outcome: None,
            diagnosis: None,
            recommendation: None,
            recap: recap.map(String::from),
            done_at: None,
        }
    }

    #[test]
    fn fix_notes() {
        let v = serde_json::json!({"line": "restarted nginx.service on rhel: ok", "ok": true});
        assert_eq!(fix_note(&v), "· restarted nginx.service on rhel: ok");
        assert_eq!(fix_note(&serde_json::json!({})), "· a fix was called");
    }

    #[test]
    fn recap_lines_format() {
        let inc = incident(3, IncidentState::Closed, Some("pi: disk was full\nmore"));
        let at = 1_700_000_000;
        let act = |tool: &str, host: Option<&str>, ok| Action {
            id: 1,
            incident: Some(3),
            at,
            mode: garrix_core::caretaker::records::ActionMode::Auto,
            tool: tool.into(),
            host: host.map(String::from),
            args: "{}".into(),
            ok,
            result: if ok {
                String::new()
            } else {
                "refused: fixes are turned off".into()
            },
        };
        let t = local_time(at).unwrap();
        let hm = format!("{:02}:{:02}", t.hour, t.minute);
        let mut nginx = act("restart_unit", Some("pi"), true);
        nginx.args = r#"{"host":"pi","unit":"nginx"}"#.into();
        let out = recap_detail(
            &inc,
            &[
                act("unit_status", Some("pi"), true),
                act("restart_unit", None, false),
                nginx,
            ],
        );
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], "pi: disk was full");
        assert_eq!(lines[1], "more");
        assert_eq!(lines[2], format!("{hm} unit_status on pi: ok"));
        assert_eq!(lines[3], format!("{hm} restart_unit: refused"));
        assert_eq!(
            lines[4],
            format!("{hm} restart_unit nginx.service on pi: ok")
        );
    }

    fn action(tool: &str, ok: bool, result: &str) -> Action {
        Action {
            id: 1,
            incident: Some(3),
            at: 1_700_000_000,
            mode: garrix_core::caretaker::records::ActionMode::Auto,
            tool: tool.into(),
            host: Some("pi".into()),
            args: "{}".into(),
            ok,
            result: result.into(),
        }
    }

    #[test]
    fn recap_says_failed_for_non_refusals() {
        let inc = incident(3, IncidentState::Closed, Some("pi: needs you — x"));
        let out = recap_detail(
            &inc,
            &[
                action("restart_unit", false, "refused: fixes are turned off"),
                action(
                    "logs",
                    false,
                    "cancelled: the conversation ended or ran out of time",
                ),
                action("overview", false, "pi is unreachable"),
                action("unit_status", true, "{}"),
                action(
                    "vacuum_journal",
                    false,
                    "cancelled after it was sent; it may have run",
                ),
            ],
        );
        let verdicts: Vec<&str> = out
            .lines()
            .skip(1)
            .map(|l| l.rsplit(": ").next().unwrap())
            .collect();
        assert_eq!(
            verdicts,
            ["refused", "failed", "failed", "ok", "may have run"],
            "{out}"
        );
    }

    #[test]
    fn recap_labels_the_suggestion() {
        let inc = incident(
            3,
            IncidentState::Closed,
            Some(
                "pi: suggestion — the journal fills /var\nSeen: x\nChecked: nothing\nSuggested: vacuum the journal",
            ),
        );
        let out = recap_detail(&inc, &[]);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(
            lines[3],
            "suggestion (from the model; check before running): vacuum the journal"
        );
        assert!(!out.contains("Suggested:"), "{out}");
    }

    #[test]
    fn incident_views() {
        assert_eq!(recaps(&[], 5), "No incidents yet.\n");
        assert_eq!(
            incidents_table(&[], 7),
            "No incidents in the last 7 days.\n"
        );
        let list = [
            incident(3, IncidentState::Closed, Some("c")),
            incident(2, IncidentState::Running, None),
            incident(1, IncidentState::Closed, Some("a")),
        ];
        assert_eq!(recaps(&list, 5), "c\n\na\n");
        assert_eq!(recaps(&list, 1), "c\n");
        let t = incidents_table(&list, 7);
        assert!(
            t.lines().nth(1).unwrap().contains("    3     2m  pi"),
            "{t}"
        );
        assert!(t.lines().nth(2).unwrap().contains("open"), "{t}");
    }

    #[test]
    fn table_shape() {
        let g = Group {
            id: 7,
            host: "rhel-server".into(),
            source: "php-fpm.service".into(),
            level: garrix_core::errors::Level::Error,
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
