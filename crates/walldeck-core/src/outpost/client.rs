// SPDX-License-Identifier: GPL-3.0-or-later
//! The Pi's side of the outpost: one request over ssh, one response back.
//!
//! The machine's `authorized_keys` forces `sudo -n /usr/local/bin/walldeck outpost`
//! for this key, so the remote command text below is ignored there; it is fixed anyway.
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncWriteExt;

use super::protocol::{Request, Response};
use crate::config::{Config, Host};
use crate::remote::{RunError, classify_ssh_failure, poll_opts};

/// The account on each machine that the caretaker key logs in as.
pub const OUTPOST_USER: &str = "walldeck-outpost";

/// How long one call may take, ssh included. The slowest fix is
/// clean_package_cache: du (30 s) + the clean itself (120 s) + du again (30 s),
/// 180 s at most; the rest is room for ssh's connect and login.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(240);

/// Most characters of a bad answer quoted in an error.
const QUOTE_CHARS: usize = 200;

/// `ssh … -- walldeck-outpost@<address> outpost`, with the caretaker key only.
pub fn outpost_cmd(host: &Host, cfg: &Config) -> tokio::process::Command {
    let mut c = tokio::process::Command::new("ssh");
    c.args(poll_opts(cfg.intervals.ssh_connect_timeout))
        .arg("-o")
        .arg("IdentitiesOnly=yes")
        .arg("-i")
        .arg(&cfg.caretaker.outpost_key);
    if let Some(p) = host.ssh_port {
        c.arg("-p").arg(p.to_string());
    }
    // `--` ends ssh's options: a destination can never be read as one
    c.arg("--")
        .arg(format!("{OUTPOST_USER}@{}", host.address()))
        .arg("outpost");
    c.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    c
}

/// Send one request to `host`'s outpost and wait for its answer.
pub async fn call(host: &Host, cfg: &Config, req: &Request) -> Result<Response, RunError> {
    if !host.outpost {
        return Err(RunError::Unreachable(format!(
            "no outpost configured on {}",
            host.name
        )));
    }
    let body = serde_json::to_vec(req).map_err(|e| RunError::Unreachable(e.to_string()))?;
    let run = async {
        let mut child = outpost_cmd(host, cfg).spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            // ssh may already be gone (no route, bad key); its exit code says why
            let _ = stdin.write_all(&body).await;
            let _ = stdin.shutdown().await;
        }
        child.wait_with_output().await
    };
    let out = match tokio::time::timeout(CALL_TIMEOUT, run).await {
        Err(_) => return Err(RunError::Timeout),
        Ok(Err(e)) => return Err(RunError::Unreachable(e.to_string())),
        Ok(Ok(o)) => o,
    };
    answer(out.status.code().unwrap_or(-1), &out.stdout, &out.stderr)
}

/// Make sense of what ssh left behind.
fn answer(code: i32, stdout: &[u8], stderr: &[u8]) -> Result<Response, RunError> {
    let stderr = String::from_utf8_lossy(stderr);
    if code == 255 {
        return Err(classify_ssh_failure(code, &stderr));
    }
    serde_json::from_slice(stdout).map_err(|_| {
        // nothing on stdout (sudo refused, binary missing): stderr says why
        let said = if stdout.iter().all(u8::is_ascii_whitespace) {
            stderr.into_owned()
        } else {
            String::from_utf8_lossy(stdout).into_owned()
        };
        let quoted: String = said.trim().chars().take(QUOTE_CHARS).collect();
        RunError::Failed {
            code,
            stderr: format!("outpost answered something that isn't JSON: {quoted}"),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Host, MetricsVia};
    use crate::outpost::protocol::{Priority, Request, parse_request};
    use crate::remote::RunError;

    fn host(outpost: bool) -> Host {
        Host {
            name: "rhel".into(),
            address: Some("10.0.0.5".into()),
            metrics: MetricsVia::Ssh,
            ssh_user: Some("you".into()),
            ssh_port: Some(2222),
            ping: true,
            tcp: Vec::new(),
            http: Vec::new(),
            outpost,
        }
    }

    fn cfg() -> Config {
        let mut c = Config::default();
        c.caretaker.outpost_key = "/k".into();
        c
    }

    fn args(c: &tokio::process::Command) -> Vec<String> {
        c.as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn command_shape() {
        let c = outpost_cmd(&host(true), &cfg());
        assert_eq!(c.as_std().get_program(), "ssh");
        let a = args(&c);
        assert!(a.windows(2).any(|w| w == ["-i", "/k"]), "{a:?}");
        assert!(a.contains(&"IdentitiesOnly=yes".to_string()));
        assert!(a.contains(&"BatchMode=yes".to_string()));
        assert!(a.windows(2).any(|w| w == ["-p", "2222"]));
        let dd = a.iter().position(|x| x == "--").unwrap();
        assert_eq!(&a[dd + 1..], ["walldeck-outpost@10.0.0.5", "outpost"]);
        assert!(
            !a.iter().any(|x| x.contains("you@")),
            "ssh_user is not used: {a:?}"
        );
        assert_eq!(OUTPOST_USER, "walldeck-outpost");
        // longer than the slowest fix (clean_package_cache: 30 + 120 + 30 s)
        assert!(CALL_TIMEOUT.as_secs() > 30 + 120 + 30);
    }

    #[tokio::test]
    async fn host_without_outpost_is_refused_locally() {
        match call(&host(false), &cfg(), &Request::Overview).await {
            Err(RunError::Unreachable(m)) => {
                assert!(m.contains("no outpost configured"), "{m}");
                assert!(m.contains("rhel"), "{m}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn round_trip_through_handle() {
        let every = [
            Request::Overview,
            Request::UnitStatus {
                unit: "nginx.service".into(),
            },
            Request::Logs {
                unit: None,
                priority: None,
                since_minutes: None,
            },
            Request::Logs {
                unit: Some("backup.timer".into()),
                priority: Some(Priority::Warning),
                since_minutes: Some(30),
            },
            Request::TopProcesses,
            Request::DiskUsage {
                mount: "/var".into(),
            },
            Request::CleanupEstimate,
            Request::RestartUnit {
                unit: "nginx.service".into(),
            },
            Request::VacuumJournal,
            Request::CleanPackageCache,
            Request::StartJob {
                unit: "nightly-backup.service".into(),
            },
        ];
        for req in every {
            let bytes = serde_json::to_vec(&req).unwrap();
            let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(v["tool"], req.name());
            if !matches!(
                req,
                Request::UnitStatus { .. }
                    | Request::Logs { .. }
                    | Request::DiskUsage { .. }
                    | Request::RestartUnit { .. }
                    | Request::StartJob { .. }
            ) {
                assert!(v.get("args").is_none(), "no args for {v}");
            }
            assert_eq!(parse_request(&bytes).unwrap(), req, "{v}");
        }
    }

    #[test]
    fn garbage_answer_is_reported() {
        let r = answer(0, b"sudo: a password is required\n", b"").unwrap_err();
        match r {
            RunError::Failed { code: 0, stderr } => {
                assert!(stderr.contains("isn't JSON"), "{stderr}");
                assert!(stderr.contains("sudo: a password"), "{stderr}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            answer(
                255,
                b"",
                b"walldeck-outpost@x: Permission denied (publickey)."
            )
            .unwrap_err(),
            RunError::AuthNeeded
        );
        match answer(1, b"", b"sudo: a password is required\n").unwrap_err() {
            RunError::Failed { code: 1, stderr } => assert!(stderr.contains("sudo"), "{stderr}"),
            other => panic!("{other:?}"),
        }
        let ok = br#"{"version":"0.1.0","ok":true,"data":{}}"#;
        assert!(answer(0, ok, b"").unwrap().ok);
    }
}
