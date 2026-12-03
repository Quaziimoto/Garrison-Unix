// SPDX-License-Identifier: GPL-3.0-or-later
//! Merges triggers per host into incidents. In memory it holds only open ones
//! (queued and running); the store is the durable record.
use super::records::{Outcome, recap_text};
use super::triggers::Trigger;
use crate::errors::store::Store;

/// Triggers for a host within this long of its incident opening are one incident.
pub const MERGE_SECS: u64 = 60;
/// More open incidents than this are closed unlooked-at.
pub const MAX_OPEN: usize = 10;
/// For this long after a host's incident closes, its new triggers are added to
/// that incident instead of starting another look: a flapping host or a storm
/// makes one item, not dozens.
pub const QUIET_SECS: u64 = 15 * 60;

const TOO_MANY: &str = "not looked at: too many problems at once";

#[derive(Debug)]
struct Open {
    id: i64,
    host: String,
    opened_at: u64,
    running: bool,
}

/// A host whose incident just closed.
#[derive(Debug)]
struct Quiet {
    id: i64,
    host: String,
    until: u64,
}

#[derive(Debug, Default)]
pub struct Queue {
    open: Vec<Open>,
    quiet: Vec<Quiet>,
}

impl Queue {
    pub fn new() -> Queue {
        Queue::default()
    }

    pub fn push(&mut self, t: &Trigger, now: u64, store: &mut Store) -> rusqlite::Result<()> {
        self.quiet.retain(|q| now < q.until);
        if let Some(q) = self.quiet.iter().find(|q| q.host == t.host) {
            if store.add_late_trigger(q.id, &t.text)? {
                return Ok(());
            }
            // Pruned from the store: forget it.
            let id = q.id;
            self.quiet.retain(|q| q.id != id);
        }
        if let Some(i) = self.open.iter().position(|o| o.host == t.host) {
            if store.add_trigger(self.open[i].id, &t.text)? {
                return Ok(());
            }
            // Closed elsewhere: forget it and start over.
            self.open.remove(i);
        }
        let id = store.open_incident(&t.host, &t.text, now)?;
        if self.open.len() >= MAX_OPEN {
            if let Some(mut inc) = store.incident(id)? {
                inc.outcome = Some(Outcome::NeedsYou);
                inc.diagnosis = Some(TOO_MANY.to_string());
                let recap = recap_text(&inc, &[]);
                store.close_incident(id, now, Outcome::NeedsYou, TOO_MANY, None, &recap)?;
            }
            self.quiet_down(id, &t.host, now);
            return Ok(());
        }
        self.open.push(Open {
            id,
            host: t.host.clone(),
            opened_at: now,
            running: false,
        });
        Ok(())
    }

    /// The oldest queued incident whose merge window has passed; marks it running.
    pub fn next_ready(&mut self, now: u64) -> Option<(i64, String)> {
        let o = self
            .open
            .iter_mut()
            .filter(|o| !o.running && now >= o.opened_at + MERGE_SECS)
            .min_by_key(|o| (o.opened_at, o.id))?;
        o.running = true;
        Some((o.id, o.host.clone()))
    }

    /// The incident closed at `now`; for `QUIET_SECS` its host's new triggers
    /// are added to it without another look.
    pub fn finish(&mut self, id: i64, now: u64) {
        if let Some(i) = self.open.iter().position(|o| o.id == id) {
            let o = self.open.remove(i);
            self.quiet_down(o.id, &o.host, now);
        }
    }

    fn quiet_down(&mut self, id: i64, host: &str, now: u64) {
        self.quiet.retain(|q| q.host != host);
        self.quiet.push(Quiet {
            id,
            host: host.to_string(),
            until: now + QUIET_SECS,
        });
    }

    pub fn open_count(&self) -> usize {
        self.open.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caretaker::records::IncidentState;

    fn trig(host: &str, text: &str) -> Trigger {
        Trigger {
            host: host.into(),
            text: text.into(),
        }
    }

    #[test]
    fn triggers_within_60s_merge() {
        let mut s = Store::in_memory();
        let mut q = Queue::new();
        q.push(&trig("nas", "a"), 1000, &mut s).unwrap();
        q.push(&trig("nas", "b"), 1030, &mut s).unwrap();
        assert_eq!(q.open_count(), 1);
        assert_eq!(q.next_ready(1059), None);
        let (id, host) = q.next_ready(1060).unwrap();
        assert_eq!(host, "nas");
        assert_eq!(s.incident(id).unwrap().unwrap().triggers, ["a", "b"]);
        assert_eq!(q.next_ready(2000), None, "already running");
    }

    #[test]
    fn flapping_host_makes_one_incident_while_open() {
        let mut s = Store::in_memory();
        let mut q = Queue::new();
        for i in 0..5 {
            q.push(&trig("nas", &format!("t{i}")), 1000 + i * 150, &mut s)
                .unwrap();
        }
        assert_eq!(q.open_count(), 1);
        let (id, _) = q.next_ready(1700).unwrap();
        q.push(&trig("nas", "t5"), 1800, &mut s).unwrap();
        assert_eq!(s.incident(id).unwrap().unwrap().triggers.len(), 6);
        assert_eq!(q.open_count(), 1);
        q.finish(id, 1900);
        s.close_incident(id, 1900, Outcome::NoAction, "ok", None, "r")
            .unwrap();
        q.push(&trig("nas", "soon"), 2000, &mut s).unwrap();
        assert_eq!(q.open_count(), 0, "within the quiet time: no new look");
        assert_eq!(s.incident(id).unwrap().unwrap().triggers.len(), 7);
        q.push(&trig("nas", "later"), 1900 + QUIET_SECS, &mut s)
            .unwrap();
        let (id2, _) = q.next_ready(1960 + QUIET_SECS).unwrap();
        assert_ne!(id, id2);
    }

    #[test]
    fn quiet_time_is_per_host() {
        let mut s = Store::in_memory();
        let mut q = Queue::new();
        q.push(&trig("nas", "a"), 1000, &mut s).unwrap();
        let (id, _) = q.next_ready(1060).unwrap();
        q.finish(id, 1100);
        q.push(&trig("router", "b"), 1200, &mut s).unwrap();
        assert_eq!(q.next_ready(1260).unwrap().1, "router");
    }

    #[test]
    fn closed_elsewhere_opens_a_new_incident() {
        let mut s = Store::in_memory();
        let mut q = Queue::new();
        q.push(&trig("nas", "a"), 1000, &mut s).unwrap();
        let (id, _) = q.next_ready(1060).unwrap();
        s.close_incident(id, 1061, Outcome::NoAction, "ok", None, "r")
            .unwrap();
        q.push(&trig("nas", "b"), 1100, &mut s).unwrap();
        let (id2, _) = q.next_ready(1160).unwrap();
        assert_ne!(id, id2);
    }

    #[test]
    fn too_many_open_incidents_skip_the_model() {
        let mut s = Store::in_memory();
        let mut q = Queue::new();
        for i in 0..12 {
            q.push(&trig(&format!("h{i}"), "down"), 1000, &mut s)
                .unwrap();
        }
        assert_eq!(q.open_count(), MAX_OPEN);
        let all = s.incidents(0, 100).unwrap();
        assert_eq!(all.len(), 12);
        let closed: Vec<_> = all
            .iter()
            .filter(|i| i.state == IncidentState::Closed)
            .collect();
        assert_eq!(closed.len(), 2);
        for inc in closed {
            assert_eq!(inc.outcome, Some(Outcome::NeedsYou));
            assert_eq!(
                inc.diagnosis.as_deref(),
                Some("not looked at: too many problems at once")
            );
            assert_eq!(inc.recommendation, None);
            let mut expect = inc.clone();
            expect.recap = None;
            assert_eq!(
                inc.recap.as_deref(),
                Some(recap_text(&expect, &[]).as_str())
            );
        }
        // an overflow host fails again a minute later: still one item
        let late = closed_ids(&s)[1];
        q.push(&trig("h11", "worse"), 1060, &mut s).unwrap();
        assert_eq!(s.incidents(0, 100).unwrap().len(), 12);
        assert_eq!(
            s.incident(late).unwrap().unwrap().triggers,
            ["down", "worse"]
        );
    }

    fn closed_ids(s: &Store) -> Vec<i64> {
        let mut ids: Vec<i64> = s
            .incidents(0, 100)
            .unwrap()
            .iter()
            .filter(|i| i.state == IncidentState::Closed)
            .map(|i| i.id)
            .collect();
        ids.sort();
        ids
    }

    #[test]
    fn ready_is_oldest_first() {
        let mut s = Store::in_memory();
        let mut q = Queue::new();
        q.push(&trig("b", "x"), 1000, &mut s).unwrap();
        q.push(&trig("a", "x"), 1010, &mut s).unwrap();
        assert_eq!(q.next_ready(2000).unwrap().1, "b");
        assert_eq!(q.next_ready(2000).unwrap().1, "a");
        assert_eq!(q.next_ready(2000), None);
    }
}
