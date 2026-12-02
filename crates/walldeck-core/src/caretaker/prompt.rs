// SPDX-License-Identifier: GPL-3.0-or-later
//! The system prompt.
use crate::backup;
use crate::caretaker::toolbox::outpost_hosts;
use crate::config::Config;

/// Who the model is and how it answers. The machines and the time follow it.
pub const SYSTEM_PROMPT: &str = "\
You are the caretaker of a small homelab. You answer its owner's questions about the machines.
You can look, but you cannot change anything yet: no restarts, no cleanups, no fixes.
Check homelab_status first. Ask a machine directly only when the question needs more.
Use the fewest tool calls you can.
Say plainly what you checked and what you found.
If you are not sure, say so. Never invent output, numbers or log lines you did not see.
Answer in a few short sentences or a short list.";

/// The system message: the prompt, the machines with an outpost, and the time now.
pub fn system_message(cfg: &Config, now_unix: u64) -> String {
    let hosts = outpost_hosts(cfg);
    let machines = if hosts.is_empty() {
        "none have an outpost yet; you can only use homelab_status".to_string()
    } else {
        hosts.join(", ")
    };
    let (y, m, d, hh, mm) = backup::utc(now_unix);
    format!(
        "{SYSTEM_PROMPT}\nMachines you can look at: {machines}\nCurrent time (UTC): {y:04}-{m:02}-{d:02} {hh:02}:{mm:02}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Host;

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
        let m = system_message(&cfg, 0);
        assert!(m.starts_with(SYSTEM_PROMPT));
        let lines: Vec<&str> = m.lines().collect();
        let n = lines.len();
        assert_eq!(lines[n - 2], "Machines you can look at: rhel");
        assert_eq!(lines[n - 1], "Current time (UTC): 1970-01-01 00:00");

        cfg.hosts.push(host("nas", true));
        let m = system_message(&cfg, 1_796_169_600 + 3 * 3600 + 7 * 60);
        assert!(m.contains("\nMachines you can look at: rhel, nas\n"), "{m}");
        assert!(m.ends_with("\nCurrent time (UTC): 2026-12-02 03:07"), "{m}");

        let m = system_message(&Config::default(), 0);
        assert!(
            m.contains(
                "\nMachines you can look at: none have an outpost yet; you can only use homelab_status\n"
            ),
            "{m}"
        );
    }

    #[test]
    fn prompt_is_short() {
        assert!(SYSTEM_PROMPT.lines().count() <= 12);
        assert!(SYSTEM_PROMPT.contains("homelab_status"));
    }
}
