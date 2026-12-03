// SPDX-License-Identifier: GPL-3.0-or-later
//! The six read-only tools.
//!
//! Each tool runs fixed programs through [`Exec`]; request data only ever
//! reaches a program as a single, already validated argv entry. No shell is
//! used except `sh -c` of the fixed [`metrics::SNIPPET`].
use std::time::Duration;

use serde_json::{Value, json};

use super::exec::{Exec, Output};
use super::protocol::Request;
use crate::metrics;

const SHORT: Duration = Duration::from_secs(10);
const LONG: Duration = Duration::from_secs(30);
const MAX_LOG_LINES: usize = 100;
const MAX_LOG_LINE_CHARS: usize = 300;
const MAX_DU_ENTRIES: usize = 15;
const TOP_N: usize = 10;
pub(super) const PACMAN_CACHE: &str = "/var/cache/pacman/pkg";
pub(super) const DNF_CACHE: &str = "/var/cache/dnf";
pub(super) const APT_CACHE: &str = "/var/cache/apt/archives";
const PACKAGE_CACHES: [&str; 3] = [PACMAN_CACHE, DNF_CACHE, APT_CACHE];

pub(super) fn args(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// Run a read-only tool. Fix variants are refused.
pub async fn run_read(req: &Request, exec: &impl Exec) -> Result<Value, String> {
    match req {
        Request::Overview => overview(exec).await,
        Request::UnitStatus { unit } => unit_status(unit, exec).await,
        Request::Logs {
            unit,
            priority,
            since_minutes,
        } => {
            let mut a = args(&["--no-pager", "-o", "short-iso", "-n", "300"]);
            if let Some(u) = unit {
                a.push("-u".into());
                a.push(u.clone());
            }
            if let Some(p) = priority {
                a.push("-p".into());
                a.push(p.as_str().into());
            }
            a.push("--since".into());
            a.push(format!("-{}min", since_minutes.unwrap_or(60)));
            logs(&a, exec).await
        }
        Request::TopProcesses => top_processes(exec).await,
        Request::DiskUsage { mount } => disk_usage(mount, exec).await,
        Request::CleanupEstimate => cleanup_estimate(exec).await,
        Request::RestartUnit { .. }
        | Request::VacuumJournal
        | Request::CleanPackageCache
        | Request::StartJob { .. } => Err("not a read-only tool".into()),
    }
}

async fn run(exec: &impl Exec, program: &str, a: &[String], t: Duration) -> Result<Output, String> {
    exec.run(program, a, t)
        .await
        .map_err(|e| format!("could not run {program}: {e}"))
}

/// Like [`run`], but a missing program or a non-zero exit is an error.
async fn run_ok(
    exec: &impl Exec,
    program: &str,
    a: &[String],
    t: Duration,
) -> Result<Output, String> {
    let out = run(exec, program, a, t).await?;
    if out.timed_out {
        return Err(format!("{program} timed out"));
    }
    if out.code != 0 {
        return Err(format!("{program} failed (exit {})", out.code));
    }
    Ok(out)
}

async fn snapshot(exec: &impl Exec) -> Result<metrics::Snapshot, String> {
    let out = run_ok(exec, "sh", &args(&["-c", metrics::SNIPPET]), SHORT).await?;
    metrics::parse(&out.stdout).map_err(|e| format!("could not read the metrics: {e}"))
}

async fn overview(exec: &impl Exec) -> Result<Value, String> {
    let snap = snapshot(exec).await?;
    let failed = run(
        exec,
        "systemctl",
        &args(&[
            "list-units",
            "--failed",
            "--plain",
            "--no-legend",
            "--no-pager",
        ]),
        SHORT,
    )
    .await;
    // A check that did not run must not look like "nothing failed".
    let (failed_units, failed_units_error): (Option<Vec<&str>>, Option<String>) = match &failed {
        Ok(o) if o.timed_out => (None, Some("systemctl timed out".to_string())),
        Ok(o) if o.code != 0 => (None, Some(format!("systemctl failed (exit {})", o.code))),
        Ok(o) => (
            Some(
                o.stdout
                    .lines()
                    .filter_map(|l| l.split_whitespace().next())
                    .collect(),
            ),
            None,
        ),
        Err(e) => (None, Some(e.clone())),
    };
    let disks: Vec<Value> = snap
        .disks
        .iter()
        .map(|d| {
            let pct = (d.used_kb * 100).checked_div(d.size_kb).unwrap_or(0);
            json!({"mount": d.mount, "used_kb": d.used_kb, "size_kb": d.size_kb, "used_pct": pct})
        })
        .collect();
    Ok(json!({
        "uptime_secs": snap.uptime_secs,
        "load": snap.load,
        "mem_total_kb": snap.mem_total_kb,
        "mem_avail_kb": snap.mem_avail_kb,
        "swap_total_kb": snap.swap_total_kb,
        "swap_free_kb": snap.swap_free_kb,
        "disks": disks,
        "failed_units": failed_units,
        "failed_units_error": failed_units_error,
    }))
}

async fn unit_status(unit: &str, exec: &impl Exec) -> Result<Value, String> {
    let a = vec![
        "show".to_string(),
        unit.to_string(),
        "--no-pager".to_string(),
        "-p".to_string(),
        "Id,LoadState,ActiveState,SubState,Result,NRestarts,ExecMainStatus,ActiveEnterTimestamp,InactiveEnterTimestamp,UnitFileState".to_string(),
    ];
    let out = run_ok(exec, "systemctl", &a, SHORT).await?;
    let map: serde_json::Map<String, Value> = out
        .stdout
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.to_string(), Value::String(v.to_string())))
        .collect();
    Ok(Value::Object(map))
}

/// Cut to at most `max` characters.
fn cut(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

async fn logs(a: &[String], exec: &impl Exec) -> Result<Value, String> {
    let out = run_ok(exec, "journalctl", a, SHORT).await?;
    // (line, message without its timestamp, count)
    let mut merged: Vec<(&str, &str, usize)> = Vec::new();
    for line in out.stdout.lines().filter(|l| !l.starts_with("-- ")) {
        let message = line.split_once(char::is_whitespace).map_or("", |x| x.1);
        match merged.last_mut() {
            Some(last) if last.1 == message => last.2 += 1,
            _ => merged.push((line, message, 1)),
        }
    }
    let truncated = out.truncated || merged.len() > MAX_LOG_LINES;
    let skip = merged.len().saturating_sub(MAX_LOG_LINES);
    let lines: Vec<String> = merged
        .iter()
        .skip(skip)
        .map(|(line, _, n)| {
            let mut l = cut(line, MAX_LOG_LINE_CHARS);
            if *n > 1 {
                l.push_str(&format!(" ×{n}"));
            }
            l
        })
        .collect();
    Ok(json!({"lines": lines, "truncated": truncated}))
}

/// One `ps` row: pid, user, command (may hold spaces), %cpu, %mem, rss.
fn parse_ps_line(line: &str) -> Option<Value> {
    let mut head = line.split_whitespace();
    let pid: u64 = head.next()?.parse().ok()?;
    let user = head.next()?;
    let rest: Vec<&str> = head.collect();
    let n = rest.len();
    if n < 4 {
        return None;
    }
    let rss: u64 = rest[n - 1].parse().ok()?;
    let mem: f64 = rest[n - 2].parse().ok()?;
    let cpu: f64 = rest[n - 3].parse().ok()?;
    let comm = rest[..n - 3].join(" ");
    Some(
        json!({"pid": pid, "user": user, "comm": comm, "cpu_pct": cpu, "mem_pct": mem, "rss_kb": rss}),
    )
}

async fn top_processes(exec: &impl Exec) -> Result<Value, String> {
    let mut lists = Vec::new();
    for sort in ["--sort=-%cpu", "--sort=-rss"] {
        let a = args(&["-eo", "pid,user,comm,%cpu,%mem,rss", "--no-headers", sort]);
        let out = run_ok(exec, "ps", &a, SHORT).await?;
        let rows: Vec<Value> = out
            .stdout
            .lines()
            .filter_map(parse_ps_line)
            .take(TOP_N)
            .collect();
        lists.push(rows);
    }
    let by_mem = lists.pop().unwrap_or_default();
    let by_cpu = lists.pop().unwrap_or_default();
    Ok(json!({"by_cpu": by_cpu, "by_mem": by_mem}))
}

/// `du -B1` lines: bytes, whitespace, path.
fn parse_du(text: &str) -> Vec<(String, u64)> {
    text.lines()
        .filter_map(|l| {
            let (n, path) = l.split_once(char::is_whitespace)?;
            Some((path.trim_start().to_string(), n.parse().ok()?))
        })
        .collect()
}

async fn disk_usage(mount: &str, exec: &impl Exec) -> Result<Value, String> {
    let snap = snapshot(exec).await?;
    if !snap.disks.iter().any(|d| d.mount == mount) {
        return Err(format!("not a mounted filesystem: {mount}"));
    }
    let a = vec![
        "-x".to_string(),
        "-B1".to_string(),
        "-d".to_string(),
        "2".to_string(),
        "--".to_string(),
        mount.to_string(),
    ];
    let out = run(exec, "du", &a, LONG).await?;
    let mut entries = parse_du(&out.stdout);
    // du exits 1 for unreadable subdirectories; that is fine if it listed something.
    if entries.is_empty() && !out.timed_out && out.code != 0 {
        return Err(format!("du failed (exit {})", out.code));
    }
    entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    entries.truncate(MAX_DU_ENTRIES);
    let entries: Vec<Value> = entries
        .into_iter()
        .map(|(path, bytes)| json!({"path": path, "bytes": bytes}))
        .collect();
    Ok(json!({"entries": entries, "timed_out": out.timed_out, "truncated": out.truncated}))
}

/// "... take up 1.5G in the file system." -> bytes.
fn parse_journal_usage(text: &str) -> Option<u64> {
    let mut words = text.split_whitespace();
    words.find(|w| *w == "up")?;
    let size = words.next()?;
    let digits = size.find(|c: char| !(c.is_ascii_digit() || c == '.'))?;
    let (num, unit) = size.split_at(digits);
    let num: f64 = num.parse().ok()?;
    let mult: f64 = match unit.trim_end_matches('B') {
        "" => 1.0,
        "K" => 1024.0,
        "M" => 1024.0 * 1024.0,
        "G" => 1024.0 * 1024.0 * 1024.0,
        "T" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some((num * mult).round() as u64)
}

/// The journal's size on disk, from `journalctl --disk-usage`.
pub(super) async fn journal_bytes(exec: &impl Exec) -> Result<u64, String> {
    let out = run_ok(exec, "journalctl", &args(&["--disk-usage"]), SHORT).await?;
    parse_journal_usage(&out.stdout).ok_or_else(|| "could not read the journal size".to_string())
}

/// Total bytes under `dir`, from `du -s -B1`.
pub(super) async fn dir_bytes(exec: &impl Exec, dir: &str) -> Result<u64, String> {
    let o = run(exec, "du", &args(&["-s", "-B1", "--", dir]), LONG).await?;
    if o.timed_out {
        return Err("du timed out".to_string());
    }
    match parse_du(&o.stdout).first() {
        Some((_, n)) => Ok(*n),
        None => Err(format!("du failed (exit {})", o.code)),
    }
}

async fn cleanup_estimate(exec: &impl Exec) -> Result<Value, String> {
    cleanup_estimate_in(exec, &PACKAGE_CACHES, |d| {
        std::fs::metadata(d).is_ok_and(|m| m.is_dir())
    })
    .await
}

/// `cleanup_estimate` with the candidate cache dirs and the existence check
/// passed in, so tests do not depend on the host.
async fn cleanup_estimate_in(
    exec: &impl Exec,
    dirs: &[&str],
    exists: impl Fn(&str) -> bool,
) -> Result<Value, String> {
    let journal_bytes = journal_bytes(exec).await?;
    let mut bytes: Option<u64> = None;
    let mut dir: Option<&str> = None;
    let mut error: Option<String> = None;
    // Only a missing directory is skipped; a present one that cannot be
    // measured is reported.
    if let Some(d) = dirs.iter().copied().find(|d| exists(d)) {
        dir = Some(d);
        match dir_bytes(exec, d).await {
            Ok(n) => bytes = Some(n),
            Err(e) => error = Some(e),
        }
    }
    Ok(json!({
        "journal_bytes": journal_bytes,
        "package_cache_bytes": bytes,
        "package_cache_dir": dir,
        "package_cache_error": error,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outpost::exec::{FakeExec, Output};
    use crate::outpost::protocol::{Priority, Request};

    const SAMPLE: &str = include_str!("../../tests/fixtures/metrics_sample.txt");

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[tokio::test]
    async fn logs_dedupes_caps_and_cuts() {
        let mut text = String::new();
        for i in 0..50 {
            text += &format!("2026-12-02T10:00:{:02}+0000 host app[1]: same\n", i % 60);
        }
        for i in 0..349 {
            text += &format!("2026-12-02T11:00:00+0000 host app[1]: line {i}\n");
        }
        text += &format!(
            "2026-12-02T12:00:00+0000 host app[1]: {}\n",
            "x".repeat(2000)
        );
        let fake = FakeExec::new().on("journalctl", &[], Output::ok(0, &text));
        let req = Request::Logs {
            unit: Some("nginx.service".into()),
            priority: Some(Priority::Err),
            since_minutes: None,
        };
        let v = run_read(&req, &fake).await.unwrap();
        let lines = v["lines"].as_array().unwrap();
        assert_eq!(lines.len(), 100);
        assert_eq!(v["truncated"], true);
        assert_eq!(lines[99].as_str().unwrap().chars().count(), 300);
        let argv = &fake.calls()[0].1;
        let want = s(&["-u", "nginx.service", "-p", "err", "--since", "-60min"]);
        assert!(argv.windows(6).any(|w| w == want.as_slice()), "{argv:?}");

        // the merged line shows up when it is within the last 100
        let few = "2026-12-02T10:00:00+0000 h a: same\n".repeat(50);
        let fake = FakeExec::new().on("journalctl", &[], Output::ok(0, &few));
        let v = run_read(
            &Request::Logs {
                unit: None,
                priority: None,
                since_minutes: None,
            },
            &fake,
        )
        .await
        .unwrap();
        let lines = v["lines"].as_array().unwrap();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].as_str().unwrap().ends_with("×50"));
    }

    #[tokio::test]
    async fn logs_argv_never_contains_unvalidated_text() {
        let fake = FakeExec::new().on("journalctl", &[], Output::ok(0, ""));
        let req = Request::Logs {
            unit: None,
            priority: None,
            since_minutes: Some(5),
        };
        run_read(&req, &fake).await.unwrap();
        let argv = &fake.calls()[0].1;
        assert!(!argv.contains(&"-u".to_string()));
        assert!(!argv.contains(&"-p".to_string()));
        assert!(argv.windows(2).any(|w| w == ["--since", "-5min"]));
    }

    #[tokio::test]
    async fn overview_parses_snippet_and_failed_units() {
        let fake = FakeExec::new().on("sh", &["-c"], Output::ok(0, SAMPLE)).on(
            "systemctl",
            &["list-units"],
            Output::ok(
                0,
                "a.service loaded failed failed A\nb.service loaded failed failed B\n",
            ),
        );
        let v = run_read(&Request::Overview, &fake).await.unwrap();
        assert_eq!(
            v["failed_units"],
            serde_json::json!(["a.service", "b.service"])
        );
        assert_eq!(v["disks"][0]["used_pct"], 40);
        assert_eq!(v["mem_total_kb"], 16000000);
        assert_eq!(v["uptime_secs"], 275000);
    }

    #[tokio::test]
    async fn disk_usage_rejects_unknown_mount() {
        let fake = FakeExec::new().on("sh", &["-c"], Output::ok(0, SAMPLE));
        let err = run_read(
            &Request::DiskUsage {
                mount: "/nope".into(),
            },
            &fake,
        )
        .await
        .unwrap_err();
        assert!(err.contains("not a mounted filesystem"), "{err}");
        assert!(fake.calls().iter().all(|(p, _)| p != "du"));
    }

    #[tokio::test]
    async fn disk_usage_reports_timeout() {
        let partial = Output {
            code: -1,
            stdout: "300\t/a\n900\t/b\n1200\t/\n".into(),
            timed_out: true,
            ..Output::default()
        };
        let fake = FakeExec::new()
            .on("sh", &["-c"], Output::ok(0, SAMPLE))
            .on("du", &[], partial);
        let v = run_read(&Request::DiskUsage { mount: "/".into() }, &fake)
            .await
            .unwrap();
        assert_eq!(v["timed_out"], true);
        assert_eq!(v["entries"][0]["path"], "/");
        assert_eq!(v["entries"][0]["bytes"], 1200);
        assert_eq!(v["entries"].as_array().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn fix_is_not_read() {
        let fake = FakeExec::new();
        let err = run_read(&Request::VacuumJournal, &fake).await.unwrap_err();
        assert_eq!(err, "not a read-only tool");
        assert!(fake.calls().is_empty());
    }

    #[tokio::test]
    async fn unit_status_top_and_cleanup() {
        let fake = FakeExec::new()
            .on(
                "systemctl",
                &["show"],
                Output::ok(0, "Id=x.service\nActiveState=active\nNRestarts=0\n"),
            )
            .on(
                "ps",
                &["-eo"],
                Output::ok(
                    0,
                    " 1 root systemd 0.5 0.1 1000\n 2 bob my prog 9.0 2.0 5000\n",
                ),
            )
            .on(
                "journalctl",
                &["--disk-usage"],
                Output::ok(
                    0,
                    "Archived and active journals take up 1.5G in the file system.\n",
                ),
            )
            .on(
                "du",
                &["-s", "-B1", "--", "/var/cache/dnf"],
                Output::ok(0, "4096\t/var/cache/dnf\n"),
            );
        let v = run_read(
            &Request::UnitStatus {
                unit: "x.service".into(),
            },
            &fake,
        )
        .await
        .unwrap();
        assert_eq!(v["ActiveState"], "active");
        let v = run_read(&Request::TopProcesses, &fake).await.unwrap();
        assert_eq!(v["by_cpu"][1]["comm"], "my prog");
        assert_eq!(v["by_cpu"][1]["rss_kb"], 5000);
        let v = cleanup_estimate_in(&fake, &PACKAGE_CACHES, |d| d == "/var/cache/dnf")
            .await
            .unwrap();
        assert_eq!(v["journal_bytes"], 1610612736u64);
        assert_eq!(v["package_cache_bytes"], 4096);
        assert_eq!(v["package_cache_dir"], "/var/cache/dnf");
    }

    #[tokio::test]
    async fn overview_reports_failed_units_error() {
        let fake = FakeExec::new().on("sh", &["-c"], Output::ok(0, SAMPLE)).on(
            "systemctl",
            &["list-units"],
            Output::ok(1, ""),
        );
        let v = run_read(&Request::Overview, &fake).await.unwrap();
        assert!(v["failed_units"].is_null());
        assert!(v["failed_units_error"].as_str().unwrap().contains("exit 1"));
        assert_eq!(v["mem_total_kb"], 16000000);
        assert_eq!(v["disks"][0]["used_pct"], 40);
    }

    #[tokio::test]
    async fn cleanup_estimate_reports_cache_error() {
        let timed_out = Output {
            code: -1,
            timed_out: true,
            ..Output::default()
        };
        let fake = FakeExec::new()
            .on(
                "journalctl",
                &["--disk-usage"],
                Output::ok(0, "take up 1M in\n"),
            )
            .on("du", &[], timed_out);
        let v = cleanup_estimate_in(&fake, &PACKAGE_CACHES, |d| d == "/var/cache/pacman/pkg")
            .await
            .unwrap();
        assert_eq!(v["package_cache_dir"], "/var/cache/pacman/pkg");
        assert!(v["package_cache_bytes"].is_null());
        assert!(
            v["package_cache_error"]
                .as_str()
                .unwrap()
                .contains("timed out")
        );

        // no cache dir at all: du is not run, no error
        let fake = FakeExec::new().on(
            "journalctl",
            &["--disk-usage"],
            Output::ok(0, "take up 1M in\n"),
        );
        let v = cleanup_estimate_in(&fake, &PACKAGE_CACHES, |_| false)
            .await
            .unwrap();
        assert!(v["package_cache_dir"].is_null() && v["package_cache_error"].is_null());
        assert!(fake.calls().iter().all(|(p, _)| p != "du"));
    }
}
