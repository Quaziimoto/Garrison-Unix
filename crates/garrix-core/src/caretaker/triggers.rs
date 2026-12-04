// SPDX-License-Identifier: GPL-3.0-or-later
//! Turns two looks at Garrix's state into trigger lines. Pure: no clock, no I/O.
use crate::errors::Level;
use crate::errors::store::GroupState;
use crate::state::{State, Status};
use std::collections::{HashMap, VecDeque};

const MESSAGE_CHARS: usize = 200;
/// Error groups remembered; the oldest-inserted go first.
const MAX_GROUPS: usize = 5000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trigger {
    pub host: String,
    pub text: String,
}

/// What was seen last time: each host's status and the active new error groups, with
/// their levels, so a warning group that rises to error triggers too.
#[derive(Debug, Clone, Default)]
pub struct Watch {
    hosts: HashMap<String, Status>,
    /// Every group seen, by id, with the `acked_at` and the level it had.
    groups: HashMap<i64, (Option<u64>, Level)>,
    order: VecDeque<i64>,
}

fn word(s: Status) -> Option<&'static str> {
    match s {
        Status::Warn => Some("warn"),
        Status::Down => Some("down"),
        _ => None,
    }
}

impl Watch {
    /// Remember the state as it is; nothing in it triggers.
    pub fn baseline(s: &State) -> Watch {
        let mut w = Watch {
            hosts: HashMap::new(),
            groups: HashMap::new(),
            order: VecDeque::new(),
        };
        w.remember(s);
        w
    }

    fn remember(&mut self, s: &State) {
        self.hosts = s.hosts.iter().map(|h| (h.name.clone(), h.status)).collect();
        for g in &s.errors.active {
            if self.groups.insert(g.id, (g.acked_at, g.level)).is_none() {
                self.order.push_back(g.id);
            }
        }
        while self.order.len() > MAX_GROUPS {
            if let Some(old) = self.order.pop_front() {
                self.groups.remove(&old);
            }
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
                && self.groups.get(&g.id).is_none_or(|&(acked_at, level)| {
                    // reopened after an ack, or risen (Critical sorts first)
                    acked_at != g.acked_at || g.level < level
                })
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
        self.remember(s);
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
        // Acknowledged, then reopened (ack cleared): triggers again.
        let mut seen = g(1, Level::Error, GroupState::Seen);
        seen.acked_at = Some(5);
        w.diff(&state(vec![], vec![seen]));
        let t = w.diff(&state(vec![], vec![g(1, Level::Error, GroupState::New)]));
        assert_eq!(t.len(), 1);
    }

    #[test]
    fn group_returning_from_view_cap_does_not_retrigger() {
        let mut w = Watch::baseline(&state(vec![], vec![]));
        let g = group(1, Level::Error, GroupState::New, "boom");
        assert_eq!(w.diff(&state(vec![], vec![g.clone()])).len(), 1);
        assert!(w.diff(&state(vec![], vec![])).is_empty());
        assert!(w.diff(&state(vec![], vec![g])).is_empty());
    }

    #[test]
    fn acknowledged_group_that_comes_back_triggers() {
        let g = group(1, Level::Error, GroupState::New, "boom");
        let mut w = Watch::baseline(&state(vec![], vec![g.clone()]));
        w.diff(&state(vec![], vec![]));
        let mut back = g;
        back.acked_at = Some(99);
        assert_eq!(w.diff(&state(vec![], vec![back])).len(), 1);
    }

    #[test]
    fn error_level_rise_triggers() {
        let warning = group(1, Level::Warning, GroupState::New, "boom");
        let mut w = Watch::baseline(&state(vec![], vec![warning.clone()]));
        assert!(w.diff(&state(vec![], vec![warning.clone()])).is_empty());
        let mut error = warning;
        error.level = Level::Error;
        assert_eq!(
            texts(w.diff(&state(vec![], vec![error.clone()]))),
            ["error on nas from nginx.service: boom"]
        );
        // once
        assert!(w.diff(&state(vec![], vec![error.clone()])).is_empty());
        assert!(w.diff(&state(vec![], vec![])).is_empty());
        assert!(w.diff(&state(vec![], vec![error])).is_empty());
    }

    #[test]
    fn memory_is_bounded() {
        let mut w = Watch::baseline(&state(vec![], vec![]));
        let gs = (0..5100)
            .map(|i| group(i, Level::Warning, GroupState::New, "x"))
            .collect();
        w.diff(&state(vec![], gs));
        assert_eq!(w.groups.len(), MAX_GROUPS);
        assert!(!w.groups.contains_key(&0));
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
