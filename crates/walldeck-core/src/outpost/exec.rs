// SPDX-License-Identifier: GPL-3.0-or-later
//! Running programs: the seam between the outpost's tools and the machine.
//!
//! Programs are run directly (never through a shell) with a fixed argv.
use std::future::Future;
use std::io;
use std::process::Stdio;
use std::sync::Mutex;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

/// Most stdout (and stderr) bytes kept from one program.
pub const MAX_OUTPUT_BYTES: usize = 256 * 1024;

/// What a finished (or timed-out) program left behind.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    /// Output beyond [`MAX_OUTPUT_BYTES`] was discarded.
    pub truncated: bool,
    /// The program was killed for running too long.
    pub timed_out: bool,
}

impl Output {
    /// A normal finish with this exit code and stdout.
    pub fn ok(code: i32, stdout: &str) -> Self {
        Output {
            code,
            stdout: stdout.to_string(),
            ..Output::default()
        }
    }
}

/// Runs a program with a timeout. `Err` only when it could not be started.
pub trait Exec: Sync {
    fn run(
        &self,
        program: &str,
        args: &[String],
        timeout: Duration,
    ) -> impl Future<Output = io::Result<Output>> + Send;
}

/// The real thing: `tokio::process`, no shell, no stdin, and an environment of
/// only [`SYSTEM_PATH`] and `LC_ALL=C` (nothing inherited from the caller).
pub struct SystemExec;

/// `PATH` for every program the outpost runs.
pub const SYSTEM_PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";

/// Read to the end, keeping at most [`MAX_OUTPUT_BYTES`] and draining the rest.
async fn read_capped<R: AsyncRead + Unpin>(mut r: R, buf: &mut Vec<u8>, truncated: &mut bool) {
    let mut chunk = [0u8; 8192];
    loop {
        match r.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                let room = MAX_OUTPUT_BYTES.saturating_sub(buf.len());
                if n > room {
                    *truncated = true;
                }
                buf.extend_from_slice(&chunk[..n.min(room)]);
            }
        }
    }
}

impl Exec for SystemExec {
    async fn run(&self, program: &str, args: &[String], timeout: Duration) -> io::Result<Output> {
        let mut child = Command::new(program)
            .args(args)
            .env_clear()
            .env("PATH", SYSTEM_PATH)
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let out = child.stdout.take().expect("stdout is piped");
        let err = child.stderr.take().expect("stderr is piped");
        let (mut out_buf, mut err_buf) = (Vec::new(), Vec::new());
        let (mut out_cut, mut err_cut) = (false, false);
        let finished = {
            let work = async {
                let ((), (), status) = tokio::join!(
                    read_capped(out, &mut out_buf, &mut out_cut),
                    read_capped(err, &mut err_buf, &mut err_cut),
                    child.wait()
                );
                status
            };
            tokio::time::timeout(timeout, work).await
        };
        let (code, timed_out) = match finished {
            Ok(status) => (status?.code().unwrap_or(-1), false),
            Err(_) => {
                let _ = child.kill().await;
                (-1, true)
            }
        };
        Ok(Output {
            code,
            stdout: String::from_utf8_lossy(&out_buf).into_owned(),
            stderr: String::from_utf8_lossy(&err_buf).into_owned(),
            truncated: out_cut || err_cut,
            timed_out,
        })
    }
}

struct Rule {
    program: String,
    prefix: Vec<String>,
    replies: Vec<Output>,
    next: usize,
}

/// A scripted [`Exec`] for tests; it never runs anything.
///
/// `on` scripts a reply for a program and an argument prefix. When several
/// rules match a call, the longest prefix wins. Scripting the same program and
/// prefix again queues another reply: they are returned in order and the last
/// one repeats. An unscripted call returns exit code 127.
#[derive(Default)]
pub struct FakeExec {
    rules: Mutex<Vec<Rule>>,
    calls: Mutex<Vec<(String, Vec<String>)>>,
}

impl FakeExec {
    pub fn new() -> Self {
        Self::default()
    }

    /// Script a reply (see the type's docs for matching and queueing).
    pub fn on(self, program: &str, args_prefix: &[&str], reply: Output) -> Self {
        {
            let mut rules = self.rules.lock().unwrap();
            let prefix: Vec<String> = args_prefix.iter().map(|s| s.to_string()).collect();
            match rules
                .iter_mut()
                .find(|r| r.program == program && r.prefix == prefix)
            {
                Some(rule) => rule.replies.push(reply),
                None => rules.push(Rule {
                    program: program.to_string(),
                    prefix,
                    replies: vec![reply],
                    next: 0,
                }),
            }
        }
        self
    }

    /// Every call so far, as (program, argv), in order.
    pub fn calls(&self) -> Vec<(String, Vec<String>)> {
        self.calls.lock().unwrap().clone()
    }
}

impl Exec for FakeExec {
    async fn run(&self, program: &str, args: &[String], _timeout: Duration) -> io::Result<Output> {
        self.calls
            .lock()
            .unwrap()
            .push((program.to_string(), args.to_vec()));
        let mut rules = self.rules.lock().unwrap();
        let best = rules
            .iter_mut()
            .filter(|r| r.program == program && args.starts_with(&r.prefix))
            .max_by_key(|r| r.prefix.len());
        Ok(match best {
            Some(rule) => {
                let reply = rule.replies[rule.next.min(rule.replies.len() - 1)].clone();
                rule.next += 1;
                reply
            }
            None => Output {
                code: 127,
                stderr: format!("{program}: not scripted"),
                ..Output::default()
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[tokio::test]
    async fn system_exec_times_out() {
        let t = Instant::now();
        let out = SystemExec
            .run("sleep", &["5".into()], Duration::from_millis(100))
            .await
            .unwrap();
        assert!(out.timed_out);
        assert!(t.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn system_exec_sets_only_path_and_locale() {
        let out = SystemExec
            .run("env", &[], Duration::from_secs(5))
            .await
            .unwrap();
        let mut vars: Vec<&str> = out.stdout.lines().collect();
        vars.sort();
        assert_eq!(vars, ["LC_ALL=C", &format!("PATH={SYSTEM_PATH}")]);
    }

    #[tokio::test]
    async fn system_exec_caps_output() {
        let args = ["-c".into(), "400000".into(), "/dev/zero".into()];
        let out = SystemExec
            .run("head", &args, Duration::from_secs(5))
            .await
            .unwrap();
        assert!(out.stdout.len() <= MAX_OUTPUT_BYTES);
        assert!(out.truncated);
        assert!(!out.timed_out);
    }

    #[tokio::test]
    async fn fake_prefers_longest_prefix_queues_and_records() {
        let fake = FakeExec::new()
            .on("systemctl", &[], Output::ok(1, "any"))
            .on("systemctl", &["is-failed"], Output::ok(0, "failed"))
            .on("systemctl", &["is-failed"], Output::ok(1, "active"));
        let a = |s: &str| vec![s.to_string(), "x".to_string()];
        let t = Duration::from_secs(1);
        assert_eq!(
            fake.run("systemctl", &a("is-failed"), t)
                .await
                .unwrap()
                .stdout,
            "failed"
        );
        for _ in 0..2 {
            assert_eq!(
                fake.run("systemctl", &a("is-failed"), t)
                    .await
                    .unwrap()
                    .stdout,
                "active"
            );
        }
        assert_eq!(
            fake.run("systemctl", &a("show"), t).await.unwrap().stdout,
            "any"
        );
        assert_eq!(fake.run("nope", &[], t).await.unwrap().code, 127);
        assert_eq!(fake.calls().len(), 5);
    }
}
