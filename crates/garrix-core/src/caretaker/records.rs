// SPDX-License-Identifier: GPL-3.0-or-later
//! What the caretaker keeps: incidents it looked into and every tool call it made.
//! Recaps are built from the actions, never from the model's memory.
use crate::caretaker::toolbox::is_fix_tool;
use crate::errors::store::Store;
use crate::outpost::protocol::unit_name;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Records older than this go.
pub const KEEP_DAYS: u64 = 90;
const MAX_TRIGGERS: usize = 10;
const RESULT_CHARS: usize = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Recommend,
    NoAction,
    NeedsYou,
    Fixed,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Recommend => "recommend",
            Outcome::NoAction => "no_action",
            Outcome::NeedsYou => "needs_you",
            Outcome::Fixed => "fixed",
        }
    }
    pub fn parse(s: &str) -> Option<Outcome> {
        match s {
            "recommend" => Some(Outcome::Recommend),
            "no_action" => Some(Outcome::NoAction),
            "needs_you" => Some(Outcome::NeedsYou),
            "fixed" => Some(Outcome::Fixed),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IncidentState {
    Queued,
    Running,
    Closed,
}

impl IncidentState {
    fn as_str(self) -> &'static str {
        match self {
            IncidentState::Queued => "queued",
            IncidentState::Running => "running",
            IncidentState::Closed => "closed",
        }
    }
    fn parse(s: &str) -> IncidentState {
        match s {
            "running" => IncidentState::Running,
            "closed" => IncidentState::Closed,
            _ => IncidentState::Queued,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Incident {
    pub id: i64,
    pub host: String,
    pub triggers: Vec<String>,
    pub opened_at: u64,
    pub started_at: Option<u64>,
    pub closed_at: Option<u64>,
    pub state: IncidentState,
    pub outcome: Option<Outcome>,
    pub diagnosis: Option<String>,
    pub recommendation: Option<String>,
    pub recap: Option<String>,
    pub done_at: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionMode {
    Auto,
    Chat,
}

impl ActionMode {
    fn as_str(self) -> &'static str {
        match self {
            ActionMode::Auto => "auto",
            ActionMode::Chat => "chat",
        }
    }
    fn parse(s: &str) -> ActionMode {
        if s == "chat" {
            ActionMode::Chat
        } else {
            ActionMode::Auto
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Action {
    pub id: i64,
    pub incident: Option<i64>,
    pub at: u64,
    pub mode: ActionMode,
    pub tool: String,
    pub host: Option<String>,
    pub args: String,
    pub ok: bool,
    /// At most 300 characters.
    pub result: String,
}

pub struct NewAction<'a> {
    pub incident: Option<i64>,
    pub at: u64,
    pub mode: ActionMode,
    pub tool: &'a str,
    pub host: Option<&'a str>,
    pub args: &'a str,
    pub ok: bool,
    pub result: &'a str,
}

/// The result of a fix call dropped after it was sent: the outpost may have done it.
pub const SENT_THEN_CANCELLED: &str = "cancelled after it was sent; it may have run";

const INTERRUPTED: &str = "not finished: Garrix restarted or its config changed";
const INC_COLS: &str = "id, host, triggers, opened_at, started_at, closed_at, state, outcome, diagnosis, recommendation, recap, done_at";

fn opt_u64(r: &rusqlite::Row<'_>, i: usize) -> rusqlite::Result<Option<u64>> {
    Ok(r.get::<_, Option<i64>>(i)?.map(|x| x as u64))
}

fn incident_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Incident> {
    let triggers: String = r.get(2)?;
    let state: String = r.get(6)?;
    let outcome: Option<String> = r.get(7)?;
    Ok(Incident {
        id: r.get(0)?,
        host: r.get(1)?,
        triggers: serde_json::from_str(&triggers).unwrap_or_default(),
        opened_at: r.get::<_, i64>(3)? as u64,
        started_at: opt_u64(r, 4)?,
        closed_at: opt_u64(r, 5)?,
        state: IncidentState::parse(&state),
        outcome: outcome.as_deref().and_then(Outcome::parse),
        diagnosis: r.get(8)?,
        recommendation: r.get(9)?,
        recap: r.get(10)?,
        done_at: opt_u64(r, 11)?,
    })
}

fn action_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Action> {
    let mode: String = r.get(3)?;
    Ok(Action {
        id: r.get(0)?,
        incident: r.get(1)?,
        at: r.get::<_, i64>(2)? as u64,
        mode: ActionMode::parse(&mode),
        tool: r.get(4)?,
        host: r.get(5)?,
        args: r.get(6)?,
        ok: r.get(7)?,
        result: r.get(8)?,
    })
}

/// At most [`RESULT_CHARS`] characters; a cut ends in a single `…`.
fn cut_result(s: &str) -> String {
    match s.char_indices().nth(RESULT_CHARS) {
        None => s.to_string(),
        Some(_) => {
            let mut out: String = s.chars().take(RESULT_CHARS - 1).collect();
            out.push('…');
            out
        }
    }
}

impl Store {
    pub fn open_incident(&mut self, host: &str, trigger: &str, now: u64) -> rusqlite::Result<i64> {
        self.db.execute(
            "INSERT INTO incidents (host, triggers, opened_at, state) VALUES (?1, ?2, ?3, 'queued')",
            params![host, serde_json::to_string(&[trigger]).unwrap(), now as i64],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    /// Keeps the first 10 triggers; the rest are counted in a last `…and N more` entry.
    /// Adds a trigger to an incident that is still queued or running.
    pub fn add_trigger(&mut self, id: i64, trigger: &str) -> rusqlite::Result<bool> {
        self.push_trigger(id, trigger, true)
    }

    /// Adds a trigger to an incident even when it is closed: its record of
    /// what happened next, without another look.
    pub fn add_late_trigger(&mut self, id: i64, trigger: &str) -> rusqlite::Result<bool> {
        self.push_trigger(id, trigger, false)
    }

    fn push_trigger(&mut self, id: i64, trigger: &str, open_only: bool) -> rusqlite::Result<bool> {
        let open = if open_only {
            " AND state != 'closed'"
        } else {
            ""
        };
        let Some(stored) = self
            .db
            .query_row(
                &format!("SELECT triggers FROM incidents WHERE id = ?1{open}"),
                [id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        else {
            return Ok(false);
        };
        let mut list: Vec<String> = serde_json::from_str(&stored).unwrap_or_default();
        let more = list
            .get(MAX_TRIGGERS)
            .and_then(|s| s.strip_prefix("…and "))
            .and_then(|s| s.strip_suffix(" more"))
            .and_then(|n| n.parse::<u64>().ok());
        match more {
            Some(n) => list[MAX_TRIGGERS] = format!("…and {} more", n + 1),
            None if list.len() < MAX_TRIGGERS => list.push(trigger.to_string()),
            None => list.push("…and 1 more".to_string()),
        }
        let n = self.db.execute(
            &format!("UPDATE incidents SET triggers = ?2 WHERE id = ?1{open}"),
            params![id, serde_json::to_string(&list).unwrap()],
        )? > 0;
        Ok(n)
    }

    pub fn start_incident(&mut self, id: i64, now: u64) -> rusqlite::Result<bool> {
        let n = self.db.execute(
            "UPDATE incidents SET state = ?3, started_at = ?2 WHERE id = ?1 AND state = 'queued'",
            params![id, now as i64, IncidentState::Running.as_str()],
        )?;
        Ok(n > 0)
    }

    pub fn close_incident(
        &mut self,
        id: i64,
        now: u64,
        outcome: Outcome,
        diagnosis: &str,
        recommendation: Option<&str>,
        recap: &str,
    ) -> rusqlite::Result<bool> {
        let n = self.db.execute(
            "UPDATE incidents SET state = ?7, closed_at = ?2, outcome = ?3,
               diagnosis = ?4, recommendation = ?5, recap = ?6
             WHERE id = ?1 AND state != 'closed'",
            params![
                id,
                now as i64,
                outcome.as_str(),
                diagnosis,
                recommendation,
                recap,
                IncidentState::Closed.as_str()
            ],
        )?;
        Ok(n > 0)
    }

    pub fn incident(&self, id: i64) -> rusqlite::Result<Option<Incident>> {
        self.db
            .query_row(
                &format!("SELECT {INC_COLS} FROM incidents WHERE id = ?1"),
                [id],
                incident_row,
            )
            .optional()
    }

    /// Opened at or after `since`, newest first.
    pub fn incidents(&self, since: u64, limit: usize) -> rusqlite::Result<Vec<Incident>> {
        let mut st = self.db.prepare(&format!(
            "SELECT {INC_COLS} FROM incidents WHERE opened_at >= ?1
             ORDER BY opened_at DESC, id DESC LIMIT ?2"
        ))?;
        st.query_map(params![since as i64, limit as i64], incident_row)?
            .collect()
    }

    /// Closed with a suggestion or a request for you, not yet marked done; opened at or
    /// after `since`, newest first.
    pub fn waiting_on_owner(&self, since: u64) -> rusqlite::Result<Vec<Incident>> {
        let mut st = self.db.prepare(&format!(
            "SELECT {INC_COLS} FROM incidents
             WHERE state = 'closed' AND outcome IN ('needs_you', 'recommend')
               AND done_at IS NULL AND opened_at >= ?1
             ORDER BY opened_at DESC, id DESC"
        ))?;
        st.query_map([since as i64], incident_row)?.collect()
    }

    /// Returns false unless the incident is closed and not yet done.
    pub fn mark_done(&mut self, id: i64, now: u64) -> rusqlite::Result<bool> {
        let n = self.db.execute(
            "UPDATE incidents SET done_at = ?2
             WHERE id = ?1 AND state = 'closed' AND done_at IS NULL",
            params![id, now as i64],
        )?;
        Ok(n > 0)
    }

    /// At startup: whatever was queued or running will never finish. Closes them as
    /// `needs_you` and returns how many.
    pub fn interrupt_open(&mut self, now: u64) -> rusqlite::Result<usize> {
        let open: Vec<Incident> = {
            let mut st = self.db.prepare(&format!(
                "SELECT {INC_COLS} FROM incidents WHERE state IN ('queued', 'running')"
            ))?;
            st.query_map([], incident_row)?.collect::<Result<_, _>>()?
        };
        for inc in &open {
            let recap = recap_text(
                &Incident {
                    diagnosis: Some(INTERRUPTED.into()),
                    outcome: Some(Outcome::NeedsYou),
                    recommendation: None,
                    ..inc.clone()
                },
                &self.actions_for(inc.id)?,
            );
            self.close_incident(inc.id, now, Outcome::NeedsYou, INTERRUPTED, None, &recap)?;
        }
        Ok(open.len())
    }

    pub fn log_action(&mut self, a: &NewAction) -> rusqlite::Result<i64> {
        self.db.execute(
            "INSERT INTO actions (incident, at, mode, tool, host, args, ok, result)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                a.incident,
                a.at as i64,
                a.mode.as_str(),
                a.tool,
                a.host,
                a.args,
                a.ok,
                cut_result(a.result)
            ],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    /// One incident's actions, oldest first.
    pub fn actions_for(&self, incident: i64) -> rusqlite::Result<Vec<Action>> {
        let mut st = self.db.prepare(
            "SELECT id, incident, at, mode, tool, host, args, ok, result FROM actions
             WHERE incident = ?1 ORDER BY at, id",
        )?;
        st.query_map([incident], action_row)?.collect()
    }

    /// Chat actions at or after `since`, newest first, at most `limit`.
    pub fn chat_actions(&self, since: u64, limit: usize) -> rusqlite::Result<Vec<Action>> {
        let mut st = self.db.prepare(
            "SELECT id, incident, at, mode, tool, host, args, ok, result FROM actions
             WHERE mode = 'chat' AND at >= ?1 ORDER BY at DESC, id DESC LIMIT ?2",
        )?;
        st.query_map(params![since as i64, limit as i64], action_row)?
            .collect()
    }

    /// Successful background fixes with `tool` on `host` at or after `since`, for the
    /// repeat guard. `unit` must match the unit in the logged args (both normalized, so
    /// `nginx` and `nginx.service` are the same); `None` matches calls without a unit.
    /// Chat fixes are not counted.
    pub fn fix_count(
        &self,
        host: &str,
        tool: &str,
        unit: Option<&str>,
        since: u64,
    ) -> rusqlite::Result<u32> {
        let mut st = self.db.prepare(
            "SELECT args FROM actions
             WHERE mode = 'auto' AND ok = 1 AND tool = ?1 AND host = ?2 AND at >= ?3",
        )?;
        let want = unit.map(normal_unit);
        let mut n = 0;
        for args in st.query_map(params![tool, host, since as i64], |r| r.get::<_, String>(0))? {
            if logged_unit(&args?) == want {
                n += 1;
            }
        }
        Ok(n)
    }

    /// Closed incidents since `since`, counted by outcome.
    pub fn outcome_counts(&self, since: u64) -> rusqlite::Result<BTreeMap<String, u64>> {
        let mut st = self.db.prepare(
            "SELECT outcome, COUNT(*) FROM incidents
             WHERE state = 'closed' AND outcome IS NOT NULL AND closed_at >= ?1
             GROUP BY outcome",
        )?;
        st.query_map([since as i64], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64))
        })?
        .collect()
    }

    /// Drop incidents (with their actions) and chat actions older than `days`.
    /// Returns how many rows went.
    pub fn prune_caretaker(&mut self, now: u64, days: u64) -> rusqlite::Result<usize> {
        let cutoff = now.saturating_sub(days.saturating_mul(86400)) as i64;
        let tx = self.db.transaction()?;
        let a = tx.execute(
            "DELETE FROM actions WHERE at < ?1
               OR incident IN (SELECT id FROM incidents WHERE opened_at < ?1)",
            [cutoff],
        )?;
        let i = tx.execute("DELETE FROM incidents WHERE opened_at < ?1", [cutoff])?;
        tx.commit()?;
        Ok(a + i)
    }
}

/// A unit name as the outpost uses it (`nginx` → `nginx.service`); kept as given when
/// it is not a valid name.
fn normal_unit(u: &str) -> String {
    unit_name(u).unwrap_or_else(|_| u.to_string())
}

/// The normalized `unit` in a call's logged args, if any.
fn logged_unit(args: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(args).ok()?;
    Some(normal_unit(v.get("unit")?.as_str()?))
}

/// What a call acted on, from its tool, host and arguments: `restart_unit
/// nginx.service on nas`; the unit only when the arguments name one.
pub fn call_target(tool: &str, host: Option<&str>, args: &str) -> String {
    let mut s = tool.to_string();
    if let Some(u) = logged_unit(args) {
        s.push(' ');
        s.push_str(&u);
    }
    if let Some(h) = host {
        s.push_str(" on ");
        s.push_str(h);
    }
    s
}

/// How a call ended, in a word or two: `ok`, `refused`, `may have run` (a fix
/// cancelled after it was sent) or `failed`.
pub fn verdict(a: &Action) -> &'static str {
    if a.ok {
        "ok"
    } else if a.result.starts_with("refused:") {
        "refused"
    } else if a.result == SENT_THEN_CANCELLED {
        "may have run"
    } else {
        "failed"
    }
}

/// The recap shown on the wall and CLI, built only from what was recorded: the reads
/// under `Checked:`, then one `Changed:` line per fix call, however it ended.
pub fn recap_text(inc: &Incident, actions: &[Action]) -> String {
    let (fixes, reads): (Vec<&Action>, Vec<&Action>) =
        actions.iter().partition(|a| is_fix_tool(&a.tool));
    let word = match inc.outcome {
        Some(Outcome::Recommend) => "suggestion",
        Some(Outcome::NoAction) => "nothing to do",
        Some(Outcome::NeedsYou) => "needs you",
        Some(Outcome::Fixed) => "fixed",
        None => "open",
    };
    let mut seen: Vec<(String, u32)> = Vec::new();
    for a in &reads {
        let name = match &a.host {
            Some(h) => format!("{} on {h}", a.tool),
            None => a.tool.clone(),
        };
        match seen.iter_mut().find(|(n, _)| *n == name) {
            Some((_, k)) => *k += 1,
            None => seen.push((name, 1)),
        }
    }
    let mut calls = if seen.is_empty() {
        "nothing".to_string()
    } else {
        seen.iter()
            .map(|(n, k)| {
                if *k > 1 {
                    format!("{n} ×{k}")
                } else {
                    n.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let failed = reads.iter().filter(|a| !a.ok).count();
    if failed > 0 {
        calls.push_str(&format!(" ({failed} refused or failed)"));
    }
    let mut lines = vec![
        format!(
            "{}: {word} — {}",
            inc.host,
            inc.diagnosis.as_deref().unwrap_or("no diagnosis")
        ),
        format!("Seen: {}", inc.triggers.join("; ")),
        format!("Checked: {calls}"),
    ];
    for a in fixes {
        lines.push(format!(
            "Changed: {} ({})",
            call_target(&a.tool, a.host.as_deref(), &a.args),
            verdict(a)
        ));
    }
    if let Some(r) = &inc.recommendation {
        lines.push(format!("Suggested: {r}"));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 86400;

    fn act<'a>(
        incident: Option<i64>,
        at: u64,
        tool: &'a str,
        host: Option<&'a str>,
        ok: bool,
    ) -> NewAction<'a> {
        NewAction {
            incident,
            at,
            mode: if incident.is_some() {
                ActionMode::Auto
            } else {
                ActionMode::Chat
            },
            tool,
            host,
            args: "{}",
            ok,
            result: "r",
        }
    }

    #[test]
    fn fixed_round_trips() {
        assert_eq!(Outcome::parse("fixed"), Some(Outcome::Fixed));
        assert_eq!(Outcome::Fixed.as_str(), "fixed");
    }

    #[test]
    fn fix_count_counts_auto_successes_per_unit() {
        let mut s = Store::in_memory();
        let log = |s: &mut Store, at, mode, tool, host, args, ok| {
            s.log_action(&NewAction {
                incident: Some(1),
                at,
                mode,
                tool,
                host: Some(host),
                args,
                ok,
                result: "r",
            })
            .unwrap();
        };
        let nginx = r#"{"host":"rhel","unit":"nginx"}"#;
        log(
            &mut s,
            100,
            ActionMode::Auto,
            "restart_unit",
            "rhel",
            nginx,
            true,
        );
        log(
            &mut s,
            110,
            ActionMode::Auto,
            "restart_unit",
            "rhel",
            r#"{"host":"rhel","unit":"nginx.service"}"#,
            true,
        );
        // not counted: failed, chat, too old, another host, unit or tool
        log(
            &mut s,
            120,
            ActionMode::Auto,
            "restart_unit",
            "rhel",
            nginx,
            false,
        );
        log(
            &mut s,
            130,
            ActionMode::Chat,
            "restart_unit",
            "rhel",
            nginx,
            true,
        );
        log(
            &mut s,
            10,
            ActionMode::Auto,
            "restart_unit",
            "rhel",
            nginx,
            true,
        );
        log(
            &mut s,
            140,
            ActionMode::Auto,
            "restart_unit",
            "nas",
            nginx,
            true,
        );
        log(
            &mut s,
            150,
            ActionMode::Auto,
            "restart_unit",
            "rhel",
            r#"{"host":"rhel","unit":"php-fpm"}"#,
            true,
        );
        log(
            &mut s,
            160,
            ActionMode::Auto,
            "start_job",
            "rhel",
            nginx,
            true,
        );
        log(
            &mut s,
            170,
            ActionMode::Auto,
            "vacuum_journal",
            "rhel",
            r#"{"host":"rhel"}"#,
            true,
        );
        assert_eq!(
            s.fix_count("rhel", "restart_unit", Some("nginx"), 50)
                .unwrap(),
            2
        );
        assert_eq!(
            s.fix_count("rhel", "restart_unit", Some("nginx.service"), 50)
                .unwrap(),
            2
        );
        assert_eq!(s.fix_count("rhel", "vacuum_journal", None, 50).unwrap(), 1);
        assert_eq!(s.fix_count("rhel", "vacuum_journal", None, 171).unwrap(), 0);
        assert_eq!(
            s.fix_count("rhel", "clean_package_cache", None, 0).unwrap(),
            0
        );
    }

    #[test]
    fn fixed_is_not_waiting() {
        let mut s = Store::in_memory();
        let id = s.open_incident("web", "nginx failed", 100).unwrap();
        s.start_incident(id, 110).unwrap();
        s.close_incident(id, 120, Outcome::Fixed, "restarted nginx", None, "r")
            .unwrap();
        assert!(s.waiting_on_owner(0).unwrap().is_empty());
    }

    #[test]
    fn incident_lifecycle() {
        let mut s = Store::in_memory();
        let id = s.open_incident("web", "nginx failed", 100).unwrap();
        assert_eq!(
            s.incident(id).unwrap().unwrap().state,
            IncidentState::Queued
        );
        s.add_trigger(id, "nginx failed again").unwrap();
        s.start_incident(id, 110).unwrap();
        assert_eq!(
            s.incident(id).unwrap().unwrap().state,
            IncidentState::Running
        );
        s.close_incident(
            id,
            120,
            Outcome::Recommend,
            "nginx keeps failing on a bad config",
            Some("run nginx -t and fix the config"),
            "recap",
        )
        .unwrap();
        let inc = s.incident(id).unwrap().unwrap();
        assert_eq!(inc.state, IncidentState::Closed);
        assert_eq!(inc.triggers, vec!["nginx failed", "nginx failed again"]);
        assert_eq!((inc.started_at, inc.closed_at), (Some(110), Some(120)));
        assert_eq!(inc.outcome, Some(Outcome::Recommend));
        assert_eq!(
            inc.recommendation.as_deref(),
            Some("run nginx -t and fix the config")
        );
        assert_eq!(s.waiting_on_owner(0).unwrap(), vec![inc]);
        assert!(s.mark_done(id, 130).unwrap());
        assert!(s.waiting_on_owner(0).unwrap().is_empty());
        assert!(!s.mark_done(id, 140).unwrap(), "already done");
        assert!(!s.mark_done(999, 130).unwrap());
        assert_eq!(s.incident(999).unwrap(), None);
    }

    #[test]
    fn closed_incidents_are_final() {
        let mut s = Store::in_memory();
        let id = s.open_incident("a", "x", 1).unwrap();
        assert!(s.start_incident(id, 2).unwrap());
        assert!(!s.start_incident(id, 3).unwrap(), "only queued starts");
        assert!(
            s.close_incident(id, 4, Outcome::NoAction, "d1", None, "r1")
                .unwrap()
        );
        assert!(
            !s.close_incident(id, 5, Outcome::NeedsYou, "d2", Some("x"), "r2")
                .unwrap()
        );
        assert!(!s.start_incident(id, 6).unwrap());
        assert!(!s.add_trigger(id, "late").unwrap());
        let inc = s.incident(id).unwrap().unwrap();
        assert_eq!(inc.outcome, Some(Outcome::NoAction));
        assert_eq!(inc.recap.as_deref(), Some("r1"));
        assert_eq!((inc.closed_at, inc.triggers.len()), (Some(4), 1));
        assert!(!s.add_trigger(999, "x").unwrap());
    }

    #[test]
    fn mark_done_needs_a_closed_incident() {
        let mut s = Store::in_memory();
        let id = s.open_incident("a", "x", 1).unwrap();
        assert!(!s.mark_done(id, 2).unwrap());
        s.close_incident(id, 3, Outcome::NeedsYou, "d", None, "r")
            .unwrap();
        assert!(s.mark_done(id, 4).unwrap());
        assert!(!s.mark_done(id, 5).unwrap());
        assert_eq!(s.incident(id).unwrap().unwrap().done_at, Some(4));
    }

    #[test]
    fn triggers_are_capped_and_counted() {
        let mut s = Store::in_memory();
        let id = s.open_incident("web", "t0", 1).unwrap();
        for i in 1..14 {
            s.add_trigger(id, &format!("t{i}")).unwrap();
        }
        let t = s.incident(id).unwrap().unwrap().triggers;
        assert_eq!(t.len(), 11);
        assert_eq!(t[9], "t9");
        assert_eq!(t[10], "…and 4 more");
    }

    #[test]
    fn newest_first_and_since() {
        let mut s = Store::in_memory();
        let a = s.open_incident("a", "x", 10).unwrap();
        let b = s.open_incident("b", "x", 20).unwrap();
        let ids: Vec<i64> = s.incidents(0, 10).unwrap().iter().map(|i| i.id).collect();
        assert_eq!(ids, vec![b, a]);
        assert_eq!(s.incidents(15, 10).unwrap().len(), 1);
        assert_eq!(s.incidents(0, 1).unwrap().len(), 1);
    }

    #[test]
    fn interrupted_incidents_are_closed() {
        let mut s = Store::in_memory();
        let q = s.open_incident("a", "x", 1).unwrap();
        let r = s.open_incident("b", "y", 2).unwrap();
        s.start_incident(r, 3).unwrap();
        s.log_action(&act(Some(r), 4, "service_status", Some("b"), true))
            .unwrap();
        assert_eq!(s.interrupt_open(50).unwrap(), 2);
        for id in [q, r] {
            let inc = s.incident(id).unwrap().unwrap();
            assert_eq!(inc.state, IncidentState::Closed);
            assert_eq!(inc.outcome, Some(Outcome::NeedsYou));
            assert_eq!(
                inc.diagnosis.as_deref(),
                Some("not finished: Garrix restarted or its config changed")
            );
            assert_eq!(inc.closed_at, Some(50));
        }
        assert!(
            s.incident(r)
                .unwrap()
                .unwrap()
                .recap
                .unwrap()
                .contains("service_status on b")
        );
        assert_eq!(s.interrupt_open(60).unwrap(), 0);
    }

    #[test]
    fn actions_round_trip_and_cut() {
        let mut s = Store::in_memory();
        let id = s.open_incident("a", "x", 1).unwrap();
        let long = "é".repeat(1000);
        s.log_action(&NewAction {
            result: &long,
            ..act(Some(id), 5, "t2", None, true)
        })
        .unwrap();
        s.log_action(&act(Some(id), 2, "t1", Some("a"), false))
            .unwrap();
        s.log_action(&act(None, 3, "chat_tool", None, true))
            .unwrap();
        let got = s.actions_for(id).unwrap();
        assert_eq!(
            got.iter().map(|a| a.tool.as_str()).collect::<Vec<_>>(),
            ["t1", "t2"]
        );
        assert_eq!(got[1].result.chars().count(), 300);
        assert!(got[1].result.ends_with('…'));
        assert!(!got[1].result.ends_with("…(cut)"));
        assert_eq!((got[0].ok, got[0].host.as_deref()), (false, Some("a")));
        assert_eq!(got[0].mode, ActionMode::Auto);
    }

    #[test]
    fn prune_keeps_90_days() {
        let mut s = Store::in_memory();
        let now = 200 * DAY;
        let old = s.open_incident("a", "x", now - 91 * DAY).unwrap();
        let new = s.open_incident("a", "x", now - 89 * DAY).unwrap();
        s.log_action(&act(Some(old), now - 91 * DAY, "t", None, true))
            .unwrap();
        s.log_action(&act(Some(new), now - 89 * DAY, "t", None, true))
            .unwrap();
        s.log_action(&act(None, now - 91 * DAY, "chat", None, true))
            .unwrap();
        s.log_action(&act(None, now - 89 * DAY, "chat", None, true))
            .unwrap();
        assert_eq!(s.prune_caretaker(now, KEEP_DAYS).unwrap(), 3);
        assert_eq!(s.incident(old).unwrap(), None);
        assert!(s.incident(new).unwrap().is_some());
        assert!(s.actions_for(old).unwrap().is_empty());
        assert_eq!(s.actions_for(new).unwrap().len(), 1);
        let left: i64 =
            s.db.query_row("SELECT COUNT(*) FROM actions", [], |r| r.get(0))
                .unwrap();
        assert_eq!(left, 2);
    }

    #[test]
    fn chat_actions_newest_first() {
        let mut s = Store::in_memory();
        s.log_action(&act(None, 10, "old", None, true)).unwrap();
        s.log_action(&act(None, 20, "a", None, true)).unwrap();
        s.log_action(&act(Some(1), 25, "auto", None, true)).unwrap();
        s.log_action(&act(None, 30, "b", Some("pi"), false))
            .unwrap();
        let got = s.chat_actions(15, 10).unwrap();
        let tools: Vec<&str> = got.iter().map(|a| a.tool.as_str()).collect();
        assert_eq!(tools, ["b", "a"]);
        assert_eq!(s.chat_actions(0, 1).unwrap().len(), 1);
    }

    #[test]
    fn outcome_counts_since() {
        let mut s = Store::in_memory();
        for (t, o) in [
            (10, Outcome::NoAction),
            (20, Outcome::NoAction),
            (30, Outcome::NeedsYou),
        ] {
            let id = s.open_incident("a", "x", t).unwrap();
            s.close_incident(id, t, o, "d", None, "r").unwrap();
        }
        // opened before `since`, closed after it: counted
        let id = s.open_incident("a", "x", 1).unwrap();
        s.close_incident(id, 50, Outcome::Recommend, "d", None, "r")
            .unwrap();
        s.open_incident("a", "x", 40).unwrap(); // still open: not counted
        let c = s.outcome_counts(15).unwrap();
        assert_eq!(c.get("no_action"), Some(&1));
        assert_eq!(c.get("needs_you"), Some(&1));
        assert_eq!(c.get("recommend"), Some(&1));
        assert_eq!(c.len(), 3);
    }

    #[test]
    fn recap_from_actions_only() {
        let mut inc = Incident {
            id: 1,
            host: "nas".into(),
            triggers: vec!["disk full".into(), "backup late".into()],
            opened_at: 1,
            started_at: Some(2),
            closed_at: Some(3),
            state: IncidentState::Closed,
            outcome: Some(Outcome::Recommend),
            diagnosis: Some("the cache fills the disk".into()),
            recommendation: Some("clean the package cache".into()),
            recap: None,
            done_at: None,
        };
        let mk = |tool: &str, ok| Action {
            id: 0,
            incident: Some(1),
            at: 1,
            mode: ActionMode::Auto,
            tool: tool.into(),
            host: Some("nas".into()),
            args: "{}".into(),
            ok,
            result: String::new(),
        };
        let with = |mut a: Action, args: &str, result: &str| {
            a.args = args.into();
            a.result = result.into();
            a
        };
        let actions = [
            mk("disk_usage", true),
            mk("disk_usage", true),
            mk("logs", false),
            with(
                mk("restart_unit", false),
                r#"{"host":"nas","unit":"nginx"}"#,
                "refused: fixes are turned off",
            ),
            with(mk("vacuum_journal", true), r#"{"host":"nas"}"#, "{}"),
            with(
                mk("start_job", false),
                r#"{"host":"nas","unit":"backup.service"}"#,
                "error: exit 1",
            ),
            with(
                mk("restart_unit", false),
                r#"{"host":"nas","unit":"php-fpm"}"#,
                SENT_THEN_CANCELLED,
            ),
        ];
        assert_eq!(
            recap_text(&inc, &actions),
            "nas: suggestion — the cache fills the disk\n\
             Seen: disk full; backup late\n\
             Checked: disk_usage on nas ×2, logs on nas (1 refused or failed)\n\
             Changed: restart_unit nginx.service on nas (refused)\n\
             Changed: vacuum_journal on nas (ok)\n\
             Changed: start_job backup.service on nas (failed)\n\
             Changed: restart_unit php-fpm.service on nas (may have run)\n\
             Suggested: clean the package cache"
        );
        // only fixes: nothing was read
        assert_eq!(
            recap_text(&inc, &actions[4..5]),
            "nas: suggestion — the cache fills the disk\n\
             Seen: disk full; backup late\n\
             Checked: nothing\n\
             Changed: vacuum_journal on nas (ok)\n\
             Suggested: clean the package cache"
        );
        inc.outcome = Some(Outcome::NoAction);
        inc.diagnosis = Some("a blip".into());
        inc.recommendation = None;
        assert_eq!(
            recap_text(&inc, &[]),
            "nas: nothing to do — a blip\nSeen: disk full; backup late\nChecked: nothing"
        );
    }
}
