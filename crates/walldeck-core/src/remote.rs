// SPDX-License-Identifier: GPL-3.0-or-later
//! Running a shell snippet on a host, locally or over ssh. Trimmed from labdeck's `src/remote.rs`.
use crate::config::{Config, Host, MetricsVia};
use std::time::Duration;

/// Quote `s` for a POSIX shell.
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub address: String,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub connect_timeout: u64,
    pub command_timeout: Duration,
    pub local: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RunError {
    AuthNeeded,
    Unreachable(String),
    Timeout,
    /// Nothing answered: refused, timed out, no route, unknown name.
    NoResponse(String),
    Failed {
        code: i32,
        stderr: String,
    },
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunError::AuthNeeded => write!(f, "SSH key not accepted"),
            RunError::Unreachable(m) => write!(f, "unreachable: {m}"),
            RunError::Timeout => write!(f, "timed out"),
            RunError::NoResponse(m) => write!(f, "not responding: {m}"),
            RunError::Failed { code, stderr } => write!(f, "exit {code}: {}", stderr.trim()),
        }
    }
}

impl Target {
    pub fn for_host(h: &Host, cfg: &Config) -> Target {
        Target {
            address: h.address().to_string(),
            user: h.ssh_user.clone(),
            port: h.ssh_port,
            connect_timeout: cfg.intervals.ssh_connect_timeout,
            command_timeout: Duration::from_secs(cfg.intervals.command_timeout_seconds),
            local: h.metrics == MetricsVia::Local,
        }
    }

    pub fn destination(&self) -> String {
        match &self.user {
            Some(u) => format!("{u}@{}", self.address),
            None => self.address.clone(),
        }
    }
}

/// Options for every non-interactive ssh call.
pub fn poll_opts(connect_timeout: u64) -> Vec<String> {
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    [
        "BatchMode=yes".to_string(),
        format!("ConnectTimeout={connect_timeout}"),
        "StrictHostKeyChecking=accept-new".into(),
        "ControlMaster=auto".into(),
        "ControlPersist=60s".into(),
        format!("ControlPath={dir}/walldeck-%C"),
    ]
    .into_iter()
    .flat_map(|o| ["-o".to_string(), o])
    .collect()
}

pub fn batch_cmd(t: &Target, script: &str) -> tokio::process::Command {
    let mut c;
    if t.local {
        c = tokio::process::Command::new("sh");
        c.arg("-c").arg(script);
    } else {
        c = tokio::process::Command::new("ssh");
        c.args(poll_opts(t.connect_timeout));
        if let Some(p) = t.port {
            c.arg("-p").arg(p.to_string());
        }
        // `--` ends ssh's options: a destination can never be read as one
        c.arg("--")
            .arg(t.destination())
            .arg(format!("sh -c {}", shell_quote(script)));
    }
    c.stdin(std::process::Stdio::null()).kill_on_drop(true);
    c
}

pub fn classify_ssh_failure(code: i32, stderr: &str) -> RunError {
    if code == 255 {
        if stderr.contains("Permission denied")
            || stderr.contains("Too many authentication failures")
        {
            return RunError::AuthNeeded;
        }
        let msg = stderr
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("ssh failed")
            .trim();
        const NO_ANSWER: [&str; 6] = [
            "Connection refused",
            "timed out",
            "No route to host",
            "Could not resolve hostname",
            "Network is unreachable",
            "Host is down",
        ];
        if NO_ANSWER.iter().any(|p| msg.contains(p)) {
            return RunError::NoResponse(msg.to_string());
        }
        return RunError::Unreachable(msg.to_string());
    }
    RunError::Failed {
        code,
        stderr: stderr.to_string(),
    }
}

pub async fn run_batch(t: &Target, script: &str) -> Result<String, RunError> {
    let mut cmd = batch_cmd(t, script);
    let out = match tokio::time::timeout(t.command_timeout, cmd.output()).await {
        Err(_) => return Err(RunError::Timeout),
        Ok(Err(e)) => return Err(RunError::Unreachable(e.to_string())),
        Ok(Ok(o)) => o,
    };
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let code = out.status.code().unwrap_or(-1);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if t.local {
        Err(RunError::Failed { code, stderr })
    } else {
        Err(classify_ssh_failure(code, &stderr))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(c: &tokio::process::Command) -> Vec<String> {
        c.as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    fn remote() -> Target {
        Target {
            address: "rhel".into(),
            user: Some("you".into()),
            port: Some(2222),
            connect_timeout: 4,
            command_timeout: Duration::from_secs(5),
            local: false,
        }
    }

    #[test]
    fn shell_quote_apostrophe() {
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
    }

    #[test]
    fn ssh_command_shape() {
        let c = batch_cmd(&remote(), "echo hi");
        assert_eq!(c.as_std().get_program(), "ssh");
        let a = args(&c);
        let dd = a.iter().position(|x| x == "--").unwrap();
        assert_eq!(a[dd + 1], "you@rhel");
        assert_eq!(a[dd + 2], "sh -c 'echo hi'");
        assert!(a.windows(2).any(|w| w == ["-p", "2222"]));
        assert!(a.contains(&"BatchMode=yes".to_string()));
    }

    #[test]
    fn local_command_uses_sh() {
        let t = Target {
            local: true,
            ..remote()
        };
        let c = batch_cmd(&t, "echo hi");
        assert_eq!(c.as_std().get_program(), "sh");
        assert_eq!(args(&c), vec!["-c", "echo hi"]);
    }

    #[test]
    fn classify() {
        assert_eq!(
            classify_ssh_failure(255, "you@rhel: Permission denied (publickey)."),
            RunError::AuthNeeded
        );
        assert!(matches!(
            classify_ssh_failure(255, "ssh: connect to host rhel port 22: Connection refused"),
            RunError::NoResponse(_)
        ));
        assert!(matches!(
            classify_ssh_failure(1, "boom"),
            RunError::Failed { code: 1, .. }
        ));
    }

    #[tokio::test]
    async fn local_run_and_failure() {
        let t = Target {
            local: true,
            ..remote()
        };
        assert_eq!(run_batch(&t, "echo ok").await.unwrap(), "ok\n");
        assert!(matches!(
            run_batch(&t, "echo bad >&2; exit 3").await,
            Err(RunError::Failed { code: 3, .. })
        ));
    }

    #[tokio::test]
    async fn timeout() {
        let t = Target {
            local: true,
            command_timeout: Duration::from_millis(100),
            ..remote()
        };
        assert_eq!(run_batch(&t, "sleep 5").await, Err(RunError::Timeout));
    }
}
