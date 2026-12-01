// SPDX-License-Identifier: GPL-3.0-or-later
//! `walldeck errors` / `ack` / `mute` / `unmute`: talk to a running walldeck (on the Pi or here).
use anyhow::{Context, bail};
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
        // Group derives Serialize only; read it back loosely
        let v: Vec<serde_json::Value> = r.json().await?;
        Ok(v.into_iter().filter_map(group_from_json).collect())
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
}

fn group_from_json(v: serde_json::Value) -> Option<Group> {
    let s = |k: &str| v.get(k)?.as_str().map(str::to_string);
    let n = |k: &str| v.get(k)?.as_u64();
    Some(Group {
        id: v.get("id")?.as_i64()?,
        host: s("host")?,
        source: s("source")?,
        level: walldeck_core::errors::Level::parse(&s("level")?)?,
        template: s("template")?,
        message: s("message")?,
        samples: v
            .get("samples")?
            .as_array()?
            .iter()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect(),
        count: n("count")?,
        first_seen: n("first_seen")?,
        last_seen: n("last_seen")?,
        state: match s("state")?.as_str() {
            "seen" => GroupState::Seen,
            "muted" => GroupState::Muted,
            _ => GroupState::New,
        },
        acked_at: n("acked_at"),
    })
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
        let back = group_from_json(serde_json::to_value(&g).unwrap()).unwrap();
        assert_eq!(back, g);
        assert_eq!(table(&[]), "No error groups.\n");
    }
}
