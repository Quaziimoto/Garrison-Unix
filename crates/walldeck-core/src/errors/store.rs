// SPDX-License-Identifier: GPL-3.0-or-later
//! SQLite store of error groups. Raw lines stay in the journal; this keeps one row per
//! group (host + source + message template) with a count and a few sample lines.
use super::normalize::template;
use super::{ErrorEvent, Level};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Sample lines kept per group.
pub const SAMPLES: usize = 5;
/// A new group leaves the wall after this long without a repeat.
pub const ACTIVE_FOR_SECS: u64 = 24 * 3600;
/// An acknowledged group comes back as new only if it repeats after this long quiet,
/// so a crash loop you acknowledged doesn't keep returning.
pub const QUIET_BEFORE_RENEW_SECS: u64 = 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GroupState {
    New,
    Seen,
    Muted,
}

impl GroupState {
    fn as_str(self) -> &'static str {
        match self {
            GroupState::New => "new",
            GroupState::Seen => "seen",
            GroupState::Muted => "muted",
        }
    }
    fn parse(s: &str) -> GroupState {
        match s {
            "seen" => GroupState::Seen,
            "muted" => GroupState::Muted,
            _ => GroupState::New,
        }
    }
}

/// Also read back by `walldeck errors`, so it round-trips through JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Group {
    pub id: i64,
    pub host: String,
    pub source: String,
    pub level: Level,
    pub template: String,
    /// The newest message as it was logged.
    pub message: String,
    pub samples: Vec<String>,
    pub count: u64,
    pub first_seen: u64,
    pub last_seen: u64,
    pub state: GroupState,
    pub acked_at: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recorded {
    /// A group seen for the first time, or one that came back after being acknowledged.
    NewGroup(i64),
    Repeat(i64),
}

pub struct Store {
    pub(crate) db: Connection,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS groups (
    id INTEGER PRIMARY KEY,
    key TEXT NOT NULL UNIQUE,
    host TEXT NOT NULL,
    source TEXT NOT NULL,
    level TEXT NOT NULL,
    template TEXT NOT NULL,
    message TEXT NOT NULL,
    samples TEXT NOT NULL,
    count INTEGER NOT NULL,
    first_seen INTEGER NOT NULL,
    last_seen INTEGER NOT NULL,
    state TEXT NOT NULL,
    acked_at INTEGER
);
CREATE INDEX IF NOT EXISTS groups_last_seen ON groups(last_seen);
CREATE TABLE IF NOT EXISTS meta (k TEXT PRIMARY KEY, v TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS checkins (
    name TEXT PRIMARY KEY,
    last_at INTEGER NOT NULL,
    last_ok INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS incidents (
    id INTEGER PRIMARY KEY,
    host TEXT NOT NULL,
    triggers TEXT NOT NULL,
    opened_at INTEGER NOT NULL,
    started_at INTEGER,
    closed_at INTEGER,
    state TEXT NOT NULL,
    outcome TEXT,
    diagnosis TEXT,
    recommendation TEXT,
    recap TEXT,
    done_at INTEGER
);
CREATE INDEX IF NOT EXISTS incidents_opened_at ON incidents(opened_at);
CREATE TABLE IF NOT EXISTS actions (
    id INTEGER PRIMARY KEY,
    incident INTEGER,
    at INTEGER NOT NULL,
    mode TEXT NOT NULL,
    tool TEXT NOT NULL,
    host TEXT,
    args TEXT NOT NULL,
    ok INTEGER NOT NULL,
    result TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS actions_incident ON actions(incident);
CREATE INDEX IF NOT EXISTS actions_at ON actions(at);
";

const COLS: &str = "id, host, source, level, template, message, samples, count, first_seen, last_seen, state, acked_at";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Group> {
    let samples: String = r.get(6)?;
    let level: String = r.get(3)?;
    let state: String = r.get(10)?;
    Ok(Group {
        id: r.get(0)?,
        host: r.get(1)?,
        source: r.get(2)?,
        level: Level::parse(&level).unwrap_or(Level::Error),
        template: r.get(4)?,
        message: r.get(5)?,
        samples: serde_json::from_str(&samples).unwrap_or_default(),
        count: r.get::<_, i64>(7)? as u64,
        first_seen: r.get::<_, i64>(8)? as u64,
        last_seen: r.get::<_, i64>(9)? as u64,
        state: GroupState::parse(&state),
        acked_at: r.get::<_, Option<i64>>(11)?.map(|x| x as u64),
    })
}

impl Store {
    pub fn open(path: &Path) -> rusqlite::Result<Store> {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let db = Connection::open(path)?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        Store::init(db)
    }

    pub fn in_memory() -> Store {
        Store::init(Connection::open_in_memory().expect("in-memory sqlite")).expect("schema")
    }

    fn init(db: Connection) -> rusqlite::Result<Store> {
        db.execute_batch(SCHEMA)?;
        Ok(Store { db })
    }

    pub fn record(&mut self, ev: &ErrorEvent) -> rusqlite::Result<Recorded> {
        let tpl = template(&ev.message);
        let key = format!("{}\u{1f}{}\u{1f}{}", ev.host, ev.source, tpl);
        let tx = self.db.transaction()?;
        let existing = tx
            .query_row(
                &format!("SELECT {COLS} FROM groups WHERE key = ?1"),
                [&key],
                row,
            )
            .optional()?;
        let out = match existing {
            None => {
                tx.execute(
                    "INSERT INTO groups (key, host, source, level, template, message, samples, count, first_seen, last_seen, state)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8, ?8, 'new')",
                    params![
                        key,
                        ev.host,
                        ev.source,
                        ev.level.as_str(),
                        tpl,
                        ev.message,
                        serde_json::to_string(&[&ev.message]).unwrap(),
                        ev.at as i64
                    ],
                )?;
                Recorded::NewGroup(tx.last_insert_rowid())
            }
            Some(g) => {
                let mut samples = g.samples.clone();
                if !samples.contains(&ev.message) {
                    samples.push(ev.message.clone());
                    if samples.len() > SAMPLES {
                        samples.remove(0);
                    }
                }
                let came_back = g.state == GroupState::Seen
                    && ev.at.saturating_sub(g.last_seen) >= QUIET_BEFORE_RENEW_SECS;
                let state = if came_back { GroupState::New } else { g.state };
                // the worst level seen in the group wins
                let level = g.level.min(ev.level);
                tx.execute(
                    "UPDATE groups SET message = ?2, samples = ?3, count = count + 1,
                       last_seen = MAX(last_seen, ?4), state = ?5, level = ?6 WHERE id = ?1",
                    params![
                        g.id,
                        ev.message,
                        serde_json::to_string(&samples).unwrap(),
                        ev.at as i64,
                        state.as_str(),
                        level.as_str()
                    ],
                )?;
                if came_back {
                    Recorded::NewGroup(g.id)
                } else {
                    Recorded::Repeat(g.id)
                }
            }
        };
        tx.commit()?;
        Ok(out)
    }

    /// New groups that repeated within the last 24 h: what the wall shows.
    pub fn active(&self, now: u64, limit: usize) -> rusqlite::Result<Vec<Group>> {
        let mut st = self.db.prepare(&format!(
            "SELECT {COLS} FROM groups WHERE state = 'new' AND last_seen >= ?1
             ORDER BY last_seen DESC LIMIT ?2"
        ))?;
        st.query_map(
            params![now.saturating_sub(ACTIVE_FOR_SECS) as i64, limit as i64],
            row,
        )?
        .collect()
    }

    pub fn count_active(&self, now: u64) -> rusqlite::Result<u64> {
        self.db.query_row(
            "SELECT COUNT(*) FROM groups WHERE state = 'new' AND last_seen >= ?1",
            [now.saturating_sub(ACTIVE_FOR_SECS) as i64],
            |r| r.get::<_, i64>(0).map(|n| n as u64),
        )
    }

    /// Everything stored, newest first, for the admin page and `walldeck errors --all`.
    pub fn all(&self, limit: usize) -> rusqlite::Result<Vec<Group>> {
        let mut st = self.db.prepare(&format!(
            "SELECT {COLS} FROM groups ORDER BY last_seen DESC LIMIT ?1"
        ))?;
        st.query_map([limit as i64], row)?.collect()
    }

    pub fn get(&self, id: i64) -> rusqlite::Result<Option<Group>> {
        self.db
            .query_row(
                &format!("SELECT {COLS} FROM groups WHERE id = ?1"),
                [id],
                row,
            )
            .optional()
    }

    /// Returns false when there is no such group.
    pub fn set_state(&mut self, id: i64, state: GroupState, now: u64) -> rusqlite::Result<bool> {
        let acked = (state == GroupState::Seen).then_some(now as i64);
        let n = self.db.execute(
            "UPDATE groups SET state = ?2, acked_at = COALESCE(?3, acked_at) WHERE id = ?1",
            params![id, state.as_str(), acked],
        )?;
        Ok(n > 0)
    }

    /// Drop groups quiet for longer than `days`. Returns how many went.
    pub fn prune(&mut self, now: u64, days: u64) -> rusqlite::Result<usize> {
        self.db.execute(
            "DELETE FROM groups WHERE last_seen < ?1",
            [now.saturating_sub(days * 86400) as i64],
        )
    }

    /// A consistent copy of the whole database at `dest` (which must not exist yet),
    /// safe while walldeck keeps writing.
    pub fn backup_to(&self, dest: &Path) -> rusqlite::Result<()> {
        self.db
            .execute("VACUUM INTO ?1", [dest.to_string_lossy()])?;
        Ok(())
    }

    pub fn meta(&self, k: &str) -> rusqlite::Result<Option<String>> {
        self.db
            .query_row("SELECT v FROM meta WHERE k = ?1", [k], |r| r.get(0))
            .optional()
    }

    pub fn set_meta(&mut self, k: &str, v: &str) -> rusqlite::Result<()> {
        self.db.execute(
            "INSERT INTO meta (k, v) VALUES (?1, ?2) ON CONFLICT(k) DO UPDATE SET v = excluded.v",
            [k, v],
        )?;
        Ok(())
    }

    pub fn checkin(&mut self, name: &str, at: u64, ok: bool) -> rusqlite::Result<()> {
        self.db.execute(
            "INSERT INTO checkins (name, last_at, last_ok) VALUES (?1, ?2, ?3)
             ON CONFLICT(name) DO UPDATE SET last_at = excluded.last_at, last_ok = excluded.last_ok",
            params![name, at as i64, ok],
        )?;
        Ok(())
    }

    /// (last check-in time, whether it reported success).
    pub fn last_checkin(&self, name: &str) -> rusqlite::Result<Option<(u64, bool)>> {
        self.db
            .query_row(
                "SELECT last_at, last_ok FROM checkins WHERE name = ?1",
                [name],
                |r| Ok((r.get::<_, i64>(0)? as u64, r.get(1)?)),
            )
            .optional()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(host: &str, msg: &str, at: u64) -> ErrorEvent {
        ErrorEvent {
            host: host.into(),
            source: "nginx.service".into(),
            level: Level::Error,
            message: msg.into(),
            at,
        }
    }

    #[test]
    fn repeats_group_by_template() {
        let mut s = Store::in_memory();
        let a = s.record(&ev("web", "worker 12 died", 100)).unwrap();
        let b = s.record(&ev("web", "worker 13 died", 110)).unwrap();
        let c = s.record(&ev("other", "worker 13 died", 120)).unwrap();
        let Recorded::NewGroup(id) = a else { panic!() };
        assert_eq!(b, Recorded::Repeat(id));
        assert!(matches!(c, Recorded::NewGroup(x) if x != id));
        let g = s.get(id).unwrap().unwrap();
        assert_eq!(g.count, 2);
        assert_eq!(g.template, "worker # died");
        assert_eq!(g.message, "worker 13 died");
        assert_eq!(g.samples, vec!["worker 12 died", "worker 13 died"]);
        assert_eq!((g.first_seen, g.last_seen), (100, 110));
    }

    #[test]
    fn samples_are_capped_and_distinct() {
        let mut s = Store::in_memory();
        for i in 0..10 {
            s.record(&ev("web", &format!("worker {i} died"), i))
                .unwrap();
            s.record(&ev("web", &format!("worker {i} died"), i))
                .unwrap();
        }
        let g = &s.all(10).unwrap()[0];
        assert_eq!(g.samples.len(), SAMPLES);
        assert_eq!(g.samples.last().unwrap(), "worker 9 died");
        assert_eq!(g.count, 20);
    }

    #[test]
    fn worst_level_wins() {
        let mut s = Store::in_memory();
        s.record(&ev("a", "x", 1)).unwrap();
        s.record(&ErrorEvent {
            level: Level::Critical,
            ..ev("a", "x", 2)
        })
        .unwrap();
        s.record(&ErrorEvent {
            level: Level::Warning,
            ..ev("a", "x", 3)
        })
        .unwrap();
        assert_eq!(s.all(1).unwrap()[0].level, Level::Critical);
    }

    #[test]
    fn active_window_ack_and_mute() {
        let mut s = Store::in_memory();
        let now = 1_000_000;
        let Recorded::NewGroup(old) = s
            .record(&ev("a", "old", now - ACTIVE_FOR_SECS - 1))
            .unwrap()
        else {
            panic!()
        };
        let Recorded::NewGroup(fresh) = s.record(&ev("a", "fresh", now - 10)).unwrap() else {
            panic!()
        };
        let Recorded::NewGroup(muted) = s.record(&ev("a", "noisy", now - 5)).unwrap() else {
            panic!()
        };
        assert_eq!(
            s.count_active(now).unwrap(),
            3 - 1,
            "24 h quiet leaves the wall"
        );
        assert!(s.set_state(muted, GroupState::Muted, now).unwrap());
        let ids: Vec<i64> = s.active(now, 10).unwrap().iter().map(|g| g.id).collect();
        assert_eq!(ids, vec![fresh]);
        assert!(s.set_state(fresh, GroupState::Seen, now).unwrap());
        assert_eq!(s.get(fresh).unwrap().unwrap().acked_at, Some(now));
        assert!(s.active(now, 10).unwrap().is_empty());
        assert!(!s.set_state(999, GroupState::Seen, now).unwrap());
        let _ = old;
    }

    #[test]
    fn acked_group_returns_only_after_a_quiet_hour() {
        let mut s = Store::in_memory();
        let Recorded::NewGroup(id) = s.record(&ev("a", "crash", 1000)).unwrap() else {
            panic!()
        };
        s.set_state(id, GroupState::Seen, 1001).unwrap();
        // crash loop continues: stays acknowledged
        assert_eq!(
            s.record(&ev("a", "crash", 1060)).unwrap(),
            Recorded::Repeat(id)
        );
        assert_eq!(s.get(id).unwrap().unwrap().state, GroupState::Seen);
        // quiet for over an hour, then again: it's back
        assert_eq!(
            s.record(&ev("a", "crash", 1060 + QUIET_BEFORE_RENEW_SECS))
                .unwrap(),
            Recorded::NewGroup(id)
        );
        assert_eq!(s.get(id).unwrap().unwrap().state, GroupState::New);
    }

    #[test]
    fn muted_stays_muted() {
        let mut s = Store::in_memory();
        let Recorded::NewGroup(id) = s.record(&ev("a", "x", 0)).unwrap() else {
            panic!()
        };
        s.set_state(id, GroupState::Muted, 1).unwrap();
        assert_eq!(
            s.record(&ev("a", "x", 99_999)).unwrap(),
            Recorded::Repeat(id)
        );
        assert_eq!(s.get(id).unwrap().unwrap().state, GroupState::Muted);
    }

    #[test]
    fn prune_by_age() {
        let mut s = Store::in_memory();
        s.record(&ev("a", "old", 0)).unwrap();
        s.record(&ev("a", "new", 40 * 86400)).unwrap();
        assert_eq!(s.prune(40 * 86400, 30).unwrap(), 1);
        assert_eq!(s.all(10).unwrap().len(), 1);
    }

    #[test]
    fn meta_and_checkins() {
        let mut s = Store::in_memory();
        assert_eq!(s.meta("cursor").unwrap(), None);
        s.set_meta("cursor", "a").unwrap();
        s.set_meta("cursor", "b").unwrap();
        assert_eq!(s.meta("cursor").unwrap().as_deref(), Some("b"));
        s.checkin("backup", 10, true).unwrap();
        s.checkin("backup", 20, false).unwrap();
        assert_eq!(s.last_checkin("backup").unwrap(), Some((20, false)));
        assert_eq!(s.last_checkin("nope").unwrap(), None);
    }

    #[test]
    fn backup_is_a_readable_copy() {
        let dir = std::env::temp_dir().join(format!("walldeck-bak-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut s = Store::in_memory();
        s.record(&ev("a", "x", 1)).unwrap();
        s.backup_to(&dir.join("copy.db")).unwrap();
        assert_eq!(
            Store::open(&dir.join("copy.db"))
                .unwrap()
                .all(10)
                .unwrap()
                .len(),
            1
        );
        assert!(
            s.backup_to(&dir.join("copy.db")).is_err(),
            "never overwrites"
        );
    }

    #[test]
    fn survives_reopen_on_disk() {
        let p = std::env::temp_dir().join(format!("walldeck-store-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&p);
        {
            let mut s = Store::open(&p).unwrap();
            s.record(&ev("a", "x", 1)).unwrap();
        }
        assert_eq!(Store::open(&p).unwrap().all(10).unwrap().len(), 1);
        let _ = std::fs::remove_file(&p);
    }
}
