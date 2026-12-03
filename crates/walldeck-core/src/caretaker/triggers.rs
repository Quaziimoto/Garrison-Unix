// SPDX-License-Identifier: GPL-3.0-or-later
//! Turns two looks at walldeck's state into trigger lines. Pure: no clock, no I/O.
use crate::errors::Level;
use crate::errors::store::GroupState;
use crate::state::{State, Status};
use std::collections::{HashMap, HashSet};

const MESSAGE_CHARS: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trigger {
    pub host: String,
    pub text: String,
}

/// What was seen last time: each host's status and the active new error groups.
#[derive(Debug, Clone, Default)]
pub struct Watch {
    hosts: HashMap<String, Status>,
    groups: HashSet<i64>,
}

fn word(s: Status) -> Option<&'static str> {
    match s {
        Status::Warn => Some("warn"),
        Status::Down => Some("down"),
        _ => None,
    }
}

fn new_error_ids(s: &State) -> HashSet<i64> {
    s.errors
        .active
        .iter()
        .filter(|g| g.state == GroupState::New && matches!(g.level, Level::Critical | Level::Error))
        .map(|g| g.id)
        .collect()
}

impl Watch {
    /// Remember the state as it is; nothing in it triggers.
    pub fn baseline(s: &State) -> Watch {
        Watch {
            hosts: s.hosts.iter().map(|h| (h.name.clone(), h.status)).collect(),
            groups: new_error_ids(s),
        }
    }

    /// What got worse since the last call. Hosts seen for the first time are
    /// baselined unless already warn or down; hosts that vanished are forgotten.
    pub fn diff(&mut self, s: &State) -> Vec<Trigger> {
        let mut out = Vec::new();
        for h in &s.hosts {
            let worse = match self.hosts.get(&h.name) {
                Some(&prev) => h.status > prev,
                None => true,
            };
            if let (true, Some(w)) = (worse, word(h.status)) {
                out.push(Trigger {
                    host: h.name.clone(),
                    text: format!(
                        "{} is {w}: {}",
                        h.name,
                        h.reason.as_deref().unwrap_or("no reason given")
                    ),
                });
            }
        }
        for g in &s.errors.active {
            if g.state == GroupState::New
                && matches!(g.level, Level::Critical | Level::Error)
                && !self.groups.contains(&g.id)
            {
                let msg: String = g.message.chars().take(MESSAGE_CHARS).collect();
                out.push(Trigger {
                    host: g.host.clone(),
                    text: format!(
                        "{} on {} from {}: {msg}",
                        g.level.as_str(),
                        g.host,
                        g.source
                    ),
                });
            }
        }
        *self = Watch::baseline(s);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::errors::store::Group;
    use crate::state::HostState;

    fn host(name: &str, status: Status, reason: Option<&str>) -> HostState {
        let mut h = HostState::new(name, "10.0.0.1");
        h.status = status;
        h.reason = reason.map(String::from);
        h
    }

    fn group(id: i64, level: Level, state: GroupState, msg: &str) -> Group {
        Group {
            id,
            host: "nas".into(),
            source: "nginx.service".into(),
            level,
            template: msg.into(),
            message: msg.into(),
            samples: vec![],
            count: 3,
            first_seen: 1,
            last_seen: 2,
            state,
            acked_at: None,
        }
    }

    fn state(hosts: Vec<HostState>, groups: Vec<Group>) -> State {
        let mut s = State::new(&Config::default(), false);
        s.hosts = hosts;
        s.errors.active_count = groups.len() as u64;
        s.errors.active = groups;
        s
    }

    fn texts(t: Vec<Trigger>) -> Vec<String> {
        t.into_iter().map(|t| t.text).collect()
    }

    fn step(w: &mut Watch, st: Status, reason: Option<&str>) -> Vec<String> {
        texts(w.diff(&state(vec![host("nas", st, reason)], vec![])))
    }

    #[test]
    fn host_turning_warn_or_down_triggers() {
        let ok = state(vec![host("nas", Status::Ok, None)], vec![]);
        let mut w = Watch::baseline(&ok);
        assert_eq!(
            step(&mut w, Status::Warn, Some("disk / at 93%")),
            ["nas is warn: disk / at 93%"]
        );
        let mut w = Watch::baseline(&ok);
        assert_eq!(
            step(&mut w, Status::Down, Some("unreachable: no answer")),
            ["nas is down: unreachable: no answer"]
        );
        let mut w = Watch::baseline(&state(vec![host("nas", Status::Warn, None)], vec![]));
        assert_eq!(
            step(&mut w, Status::Down, None),
            ["nas is down: no reason given"]
        );
        let mut w = Watch::baseline(&state(vec![host("nas", Status::Down, None)], vec![]));
        assert!(step(&mut w, Status::Warn, Some("x")).is_empty());
        let mut w = Watch::baseline(&state(vec![host("nas", Status::Unknown, None)], vec![]));
        assert!(step(&mut w, Status::Ok, None).is_empty());
        let mut w = Watch::baseline(&state(vec![host("nas", Status::Warn, None)], vec![]));
        assert!(step(&mut w, Status::Ok, None).is_empty());
        // Staying down is not news.
        let mut w = Watch::baseline(&ok);
        assert_eq!(step(&mut w, Status::Down, None).len(), 1);
        assert!(step(&mut w, Status::Down, None).is_empty());
    }

    #[test]
    fn new_hosts_are_baselined_unless_already_bad() {
        let mut w = Watch::baseline(&state(vec![], vec![]));
        let s = state(
            vec![
                host("a", Status::Ok, None),
                host("b", Status::Down, Some("gone")),
            ],
            vec![],
        );
        assert_eq!(texts(w.diff(&s)), ["b is down: gone"]);
        // A host that vanished is forgotten, so it is new again when it returns.
        w.diff(&state(vec![], vec![]));
        assert_eq!(texts(w.diff(&s)), ["b is down: gone"]);
    }

    #[test]
    fn new_error_groups_trigger_at_error_or_worse() {
        let mut w = Watch::baseline(&state(vec![], vec![]));
        let g = |id, level, st| group(id, level, st, "boom");
        let t = w.diff(&state(vec![], vec![g(1, Level::Error, GroupState::New)]));
        assert_eq!(texts(t), ["error on nas from nginx.service: boom"]);
        let t = w.diff(&state(
            vec![],
            vec![
                g(1, Level::Error, GroupState::New),
                g(2, Level::Critical, GroupState::New),
                g(3, Level::Warning, GroupState::New),
                g(4, Level::Error, GroupState::Seen),
            ],
        ));
        assert_eq!(texts(t), ["critical on nas from nginx.service: boom"]);
        // Left the active new set (seen), then came back: reopened.
        w.diff(&state(vec![], vec![g(1, Level::Error, GroupState::Seen)]));
        let t = w.diff(&state(vec![], vec![g(1, Level::Error, GroupState::New)]));
        assert_eq!(t.len(), 1);
    }

    #[test]
    fn long_messages_are_cut() {
        let mut w = Watch::baseline(&state(vec![], vec![]));
        let long = "x".repeat(500);
        let t = w.diff(&state(
            vec![],
            vec![group(1, Level::Error, GroupState::New, &long)],
        ));
        assert_eq!(
            t[0].text,
            format!("error on nas from nginx.service: {}", "x".repeat(200))
        );
    }

    #[test]
    fn baseline_does_not_trigger() {
        let s = state(
            vec![host("nas", Status::Down, Some("gone"))],
            vec![group(1, Level::Error, GroupState::New, "boom")],
        );
        let mut w = Watch::baseline(&s);
        assert!(w.diff(&s).is_empty());
    }
}
