// SPDX-License-Identifier: GPL-3.0-or-later
//! The system prompts, and the brief an investigation starts from.
use crate::backup;
use crate::caretaker::records::Incident;
use crate::caretaker::toolbox::{cap_to, outpost_hosts};
use crate::config::Config;
use crate::errors::store::Group;
use crate::state::{HostMetrics, State, Status};

/// Who the model is and how it answers. The machines and the time follow it.
pub const SYSTEM_PROMPT: &str = "\
You are the caretaker of a small homelab. You answer its owner's questions about the machines.
You can look, but you cannot change anything yet: no restarts, no cleanups, no fixes.
Check homelab_status first. Ask a machine directly only when the question needs more.
Use the fewest tool calls you can.
Say plainly what you checked and what you found.
If you are not sure, say so. Never invent output, numbers or log lines you did not see.
Answer in a few short sentences or a short list.";

/// [`SYSTEM_PROMPT`] when `[caretaker] fixes` is on.
pub const SYSTEM_PROMPT_FIXES: &str = "\
You are the caretaker of a small homelab. You answer its owner's questions about the machines.
You can look, and you can apply a few fixes: restart_unit, vacuum_journal, clean_package_cache and start_job. Nothing else.
Fix only what the evidence points at, and only with those tools. One fix per problem.
Never repeat a fix that failed or was refused; tell the owner what to do instead.
Check homelab_status first. Ask a machine directly only when the question needs more.
Use the fewest tool calls you can.
Say plainly what you checked, what you found and what you changed.
If you are not sure, say so. Never invent output, numbers or log lines you did not see.
Answer in a few short sentences or a short list.";

/// How the model looks into one incident in the background. The machines and the time
/// follow it, as in chat.
pub const INCIDENT_PROMPT: &str = "\
You are the caretaker of a small homelab. Garrix noticed a problem on one machine; the brief says what.
Find out what is wrong and why. You can look, but you cannot change anything: no restarts, no cleanups, no fixes.
Start with what the brief points at. Use the fewest tool calls you can.
Never invent output, numbers or log lines you did not see.
When you are done, call conclude once with one outcome:
- recommend: you found the cause and a step the owner should take; put it in recommendation.
- no_action: nothing needs doing; it passed or it is harmless.
- needs_you: you could not tell what is wrong, or the owner must look.
diagnosis: one or two plain sentences on what you found and how you know.
recommendation: one concrete step, such as a command or a setting to change.
Keep each under 300 characters.";

/// [`INCIDENT_PROMPT`] when `[caretaker] fixes` is on.
pub const INCIDENT_PROMPT_FIXES: &str = "\
You are the caretaker of a small homelab. Garrix noticed a problem on one machine; the brief says what.
Find out what is wrong and why. Start with what the brief points at. Use the fewest tool calls you can.
Never invent output, numbers or log lines you did not see.
You may fix it, but only with restart_unit, vacuum_journal, clean_package_cache or start_job, and only what the evidence points at.
One fix per problem. Never repeat a fix that failed or was refused.
When you are done, call conclude once with one outcome:
- fixed: only after a fix succeeded; say what you changed.
- recommend: you found the cause and a step the owner should take; put it in recommendation. Use it, not fixed, when no fix succeeded.
- no_action: nothing needs doing; it passed or it is harmless.
- needs_you: you could not tell what is wrong, or the owner must look.
diagnosis: one or two plain sentences on what you found and how you know.
recommendation: one concrete step, such as a command or a setting to change.
Keep each under 300 characters.";

/// The chat's system message: the prompt (with the fix rules when `fixes`), the
/// machines with an outpost, and the time now.
pub fn system_message(cfg: &Config, now_unix: u64, fixes: bool) -> String {
    let prompt = if fixes {
        SYSTEM_PROMPT_FIXES
    } else {
        SYSTEM_PROMPT
    };
    with_context(prompt, cfg, now_unix)
}

/// `prompt`, then the machines with an outpost and the time now.
fn with_context(prompt: &str, cfg: &Config, now_unix: u64) -> String {
    let hosts = outpost_hosts(cfg);
    let machines = if hosts.is_empty() {
        "none have an outpost yet; you can only use homelab_status".to_string()
    } else {
        hosts.join(", ")
    };
    let (y, m, d, hh, mm) = backup::utc(now_unix);
    format!(
        "{prompt}\nMachines you can look at: {machines}\nCurrent time (UTC): {y:04}-{m:02}-{d:02} {hh:02}:{mm:02}"
    )
}

/// The system message of an investigation: [`INCIDENT_PROMPT`] (or
/// [`INCIDENT_PROMPT_FIXES`] when `fixes`), then the same machines and time lines as
/// [`system_message`].
pub fn incident_system(cfg: &Config, now_unix: u64, fixes: bool) -> String {
    let prompt = if fixes {
        INCIDENT_PROMPT_FIXES
    } else {
        INCIDENT_PROMPT
    };
    with_context(prompt, cfg, now_unix)
}

/// Error groups listed in the brief.
const BRIEF_GROUPS: usize = 5;

/// Most characters of one trigger or error message in the brief.
const BRIEF_LINE_CHARS: usize = 160;

/// Most characters of the whole brief.
const BRIEF_CHARS: usize = 1500;

/// What the investigation starts from: the triggers, the host's status and metrics, and
/// up to five of its active error groups.
pub fn incident_brief(inc: &Incident, snap: &State, groups: &[Group]) -> String {
    let name = &inc.host;
    let mut out = format!("Incident on {name}. What Garrix noticed:");
    for t in &inc.triggers {
        out += &format!("\n- {}", cap_to(t.clone(), BRIEF_LINE_CHARS));
    }
    match snap.hosts.iter().find(|h| &h.name == name) {
        None => out += &format!("\nNow: {name} is not in Garrix's view"),
        Some(h) => {
            let reason = h.reason.as_deref().unwrap_or("no reason given");
            out += &format!("\nNow: {name} is {}: {reason}", status_word(h.status));
            if let Some(m) = &h.metrics {
                out += &format!("\n{}", metrics_line(m));
            }
        }
    }
    let mine: Vec<&Group> = groups.iter().filter(|g| &g.host == name).collect();
    match mine.len() {
        0 => out += &format!("\nActive errors on {name}: none"),
        n if n <= BRIEF_GROUPS => out += &format!("\nActive errors on {name}: {n}"),
        n => out += &format!("\nActive errors on {name}: {n}, showing {BRIEF_GROUPS}:"),
    }
    for g in mine.iter().take(BRIEF_GROUPS) {
        out += &format!(
            "\n- {} from {}: {}",
            g.level.as_str(),
            g.source,
            cap_to(g.message.clone(), BRIEF_LINE_CHARS)
        );
    }
    cap_to(out, BRIEF_CHARS)
}

fn status_word(s: Status) -> &'static str {
    match s {
        Status::Ok => "ok",
        Status::Unknown => "unknown",
        Status::Warn => "warn",
        Status::Down => "down",
    }
}

/// `cpu 12%, memory 41%, disks: / 91%, /var 50%`; cpu and disks only when known.
fn metrics_line(m: &HostMetrics) -> String {
    let mut parts = Vec::new();
    if let Some(cpu) = m.cpu_pct {
        parts.push(format!("cpu {cpu:.0}%"));
    }
    parts.push(format!("memory {:.0}%", m.mem_pct));
    if !m.disks.is_empty() {
        let disks: Vec<String> = m
            .disks
            .iter()
            .map(|d| format!("{} {:.0}%", d.mount, d.used_pct))
            .collect();
        parts.push(format!("disks: {}", disks.join(", ")));
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caretaker::records::IncidentState;
    use crate::caretaker::toolbox::CUT_MARK;
    use crate::config::Host;
    use crate::errors::Level;
    use crate::errors::store::GroupState;
    use crate::state::{DiskUse, HostState};

    fn host(name: &str, outpost: bool) -> Host {
        let mut c: Config = toml::from_str(&format!("[[host]]\nname = \"{name}\"\n")).unwrap();
        let mut h = c.hosts.remove(0);
        h.outpost = outpost;
        h
    }

    #[test]
    fn system_message_lists_outpost_hosts() {
        let mut cfg = Config {
            hosts: vec![host("rhel", true), host("pi", false)],
            ..Config::default()
        };
        let m = system_message(&cfg, 0, false);
        assert!(m.starts_with(SYSTEM_PROMPT));
        let lines: Vec<&str> = m.lines().collect();
        let n = lines.len();
        assert_eq!(lines[n - 2], "Machines you can look at: rhel");
        assert_eq!(lines[n - 1], "Current time (UTC): 1970-01-01 00:00");

        cfg.hosts.push(host("nas", true));
        let m = system_message(&cfg, 1_796_169_600 + 3 * 3600 + 7 * 60, false);
        assert!(m.contains("\nMachines you can look at: rhel, nas\n"), "{m}");
        assert!(m.ends_with("\nCurrent time (UTC): 2026-12-02 03:07"), "{m}");

        let m = system_message(&Config::default(), 0, false);
        assert!(
            m.contains(
                "\nMachines you can look at: none have an outpost yet; you can only use homelab_status\n"
            ),
            "{m}"
        );
    }

    #[test]
    fn incident_prompt_mentions_conclude_and_no_changes() {
        assert!(INCIDENT_PROMPT.contains("conclude"));
        assert!(INCIDENT_PROMPT.contains("cannot change anything"));
        assert!(INCIDENT_PROMPT.lines().count() <= 14);
    }

    #[test]
    fn incident_prompt_mentions_fixes_only_when_on() {
        let cfg = Config {
            hosts: vec![host("rhel", true)],
            ..Config::default()
        };
        let fixes = [
            "restart_unit",
            "vacuum_journal",
            "clean_package_cache",
            "start_job",
        ];
        for prompt in [
            incident_system(&cfg, 0, false),
            system_message(&cfg, 0, false),
        ] {
            assert!(prompt.contains("cannot change anything"), "{prompt}");
            for fix in fixes {
                assert!(!prompt.contains(fix), "{fix} in {prompt}");
            }
            assert!(!prompt.contains("fixed"), "{prompt}");
        }
        for (prompt, chat) in [
            (incident_system(&cfg, 0, true), false),
            (system_message(&cfg, 0, true), true),
        ] {
            assert!(!prompt.contains("cannot change anything"), "{prompt}");
            for fix in fixes {
                assert!(prompt.contains(fix), "{fix} not in {prompt}");
            }
            assert!(
                prompt.contains("only what the evidence points at"),
                "{prompt}"
            );
            assert!(prompt.contains("One fix per problem"), "{prompt}");
            assert!(
                prompt.contains("Never repeat a fix that failed or was refused"),
                "{prompt}"
            );
            assert!(
                prompt.ends_with(
                    "\nMachines you can look at: rhel\nCurrent time (UTC): 1970-01-01 00:00"
                ),
                "{prompt}"
            );
            if !chat {
                assert!(prompt.contains("- fixed: "), "{prompt}");
                assert!(prompt.contains("only after a fix succeeded"), "{prompt}");
                assert!(prompt.lines().count() <= 20, "{prompt}");
            }
        }
        assert!(
            INCIDENT_PROMPT_FIXES
                .starts_with("You are the caretaker of a small homelab. Garrix noticed a problem")
        );
        assert!(SYSTEM_PROMPT_FIXES.lines().count() <= 14);
    }

    #[test]
    fn incident_system_adds_hosts_and_time() {
        let cfg = Config {
            hosts: vec![host("rhel", true), host("pi", false)],
            ..Config::default()
        };
        let m = incident_system(&cfg, 1_796_169_600 + 3 * 3600 + 7 * 60, false);
        assert_eq!(
            m,
            format!(
                "{INCIDENT_PROMPT}\nMachines you can look at: rhel\nCurrent time (UTC): 2026-12-02 03:07"
            )
        );
    }

    fn incident(host: &str, triggers: &[&str]) -> Incident {
        Incident {
            id: 7,
            host: host.into(),
            triggers: triggers.iter().map(|t| t.to_string()).collect(),
            opened_at: 0,
            started_at: None,
            closed_at: None,
            state: IncidentState::Running,
            outcome: None,
            diagnosis: None,
            recommendation: None,
            recap: None,
            done_at: None,
        }
    }

    fn group(id: i64, host: &str, source: &str, message: &str) -> Group {
        Group {
            id,
            host: host.into(),
            source: source.into(),
            level: Level::Error,
            template: message.into(),
            message: message.into(),
            samples: Vec::new(),
            count: 3,
            first_seen: 0,
            last_seen: 0,
            state: GroupState::New,
            acked_at: None,
        }
    }

    fn snapshot(hosts: Vec<HostState>) -> State {
        let mut s = State::new(&Config::default(), false);
        s.hosts = hosts;
        s
    }

    #[test]
    fn brief_lists_triggers_status_and_groups() {
        let mut rhel = HostState::new("rhel", "rhel");
        rhel.status = Status::Warn;
        rhel.reason = Some("disk / 91%".into());
        rhel.metrics = Some(HostMetrics {
            cpu_pct: Some(12.4),
            mem_pct: 40.6,
            load1: 0.5,
            nproc: 4,
            uptime_secs: 100,
            disks: vec![
                DiskUse {
                    mount: "/".into(),
                    used_pct: 91.2,
                    size_kb: 1,
                },
                DiskUse {
                    mount: "/var".into(),
                    used_pct: 50.0,
                    size_kb: 1,
                },
            ],
            os_id: None,
        });
        let snap = snapshot(vec![rhel, HostState::new("pi", "pi")]);
        let groups = vec![
            group(1, "rhel", "nginx.service", "upstream timed out"),
            group(2, "pi", "sshd", "not this host"),
        ];
        let inc = incident("rhel", &["rhel is warn: disk / 91%"]);
        assert_eq!(
            incident_brief(&inc, &snap, &groups),
            "\
Incident on rhel. What Garrix noticed:
- rhel is warn: disk / 91%
Now: rhel is warn: disk / 91%
cpu 12%, memory 41%, disks: / 91%, /var 50%
Active errors on rhel: 1
- error from nginx.service: upstream timed out"
        );
    }

    #[test]
    fn brief_without_metrics_reason_or_errors() {
        let mut rhel = HostState::new("rhel", "rhel");
        rhel.status = Status::Down;
        let snap = snapshot(vec![rhel]);
        let inc = incident("rhel", &["rhel is down", "rhel: new error"]);
        assert_eq!(
            incident_brief(&inc, &snap, &[]),
            "\
Incident on rhel. What Garrix noticed:
- rhel is down
- rhel: new error
Now: rhel is down: no reason given
Active errors on rhel: none"
        );
        // a host Garrix no longer shows
        let brief = incident_brief(&incident("gone", &["gone is down"]), &snap, &[]);
        assert!(
            brief.contains("\nNow: gone is not in Garrix's view\n"),
            "{brief}"
        );
    }

    #[test]
    fn brief_caps_groups_and_messages() {
        let mut rhel = HostState::new("rhel", "rhel");
        rhel.status = Status::Warn;
        rhel.metrics = Some(HostMetrics {
            cpu_pct: None,
            mem_pct: 5.0,
            load1: 0.0,
            nproc: 1,
            uptime_secs: 0,
            disks: Vec::new(),
            os_id: None,
        });
        let snap = snapshot(vec![rhel]);
        let long = "z".repeat(1000);
        let groups: Vec<Group> = (0..8).map(|i| group(i, "rhel", "app", &long)).collect();
        let triggers: Vec<String> = (0..10).map(|_| "t".repeat(400)).collect();
        let triggers: Vec<&str> = triggers.iter().map(String::as_str).collect();
        let brief = incident_brief(&incident("rhel", &triggers), &snap, &groups);
        assert!(
            brief.chars().count() <= 1500 + CUT_MARK.chars().count(),
            "{brief}"
        );
        let brief = incident_brief(&incident("rhel", &["warn"]), &snap, &groups);
        assert!(brief.contains("\nmemory 5%\n"), "{brief}");
        assert!(
            brief.contains("\nActive errors on rhel: 8, showing 5:\n"),
            "{brief}"
        );
        let lines: Vec<&str> = brief
            .lines()
            .filter(|l| l.starts_with("- error from"))
            .collect();
        assert_eq!(lines.len(), 5);
        assert_eq!(
            lines[0],
            format!("- error from app: {}{CUT_MARK}", "z".repeat(160))
        );
    }

    #[test]
    fn prompt_is_short() {
        assert!(SYSTEM_PROMPT.lines().count() <= 12);
        assert!(SYSTEM_PROMPT.contains("homelab_status"));
    }
}
