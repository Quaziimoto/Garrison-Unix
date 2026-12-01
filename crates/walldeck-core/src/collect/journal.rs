// SPDX-License-Identifier: GPL-3.0-or-later
//! Following journals with `journalctl` and storing the errors in them.
use crate::errors::journal;
use crate::hub::Hub;
use crate::state::now_unix;
use std::sync::Arc;
use std::time::Duration;

/// Journal entries older than this are history, not news: a machine that starts uploading
/// sends its whole journal first, and that must not flood the wall.
pub const MAX_BACKLOG_SECS: u64 = 24 * 3600;

pub fn fresh_enough(at: u64, now: u64) -> bool {
    now.saturating_sub(at) <= MAX_BACKLOG_SECS
}

fn cursor_key(which: &str) -> String {
    format!("journal_cursor:{which}")
}

/// Follow one journal for as long as the collectors run, restarting `journalctl` if it dies.
pub async fn follow_journal(hub: Arc<Hub>, which: String, dir: Option<String>, program: String) {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
    let source = format!("errors:{which}");
    let mark = |res: Result<(), String>| {
        hub.update(|s| {
            if let Some(src) = s.sources.get_mut(&source) {
                src.record(now_unix(), res);
            }
        })
    };
    loop {
        if let Some(d) = dir.as_deref().filter(|d| !std::path::Path::new(d).is_dir()) {
            mark(Err(format!(
                "{d} does not exist (is systemd-journal-remote set up?)"
            )));
            tokio::time::sleep(Duration::from_secs(30)).await;
            continue;
        }
        let cursor = hub.store().meta(&cursor_key(&which)).ok().flatten();
        let mut cmd = tokio::process::Command::new(&program);
        cmd.args(journal::journalctl_args(dir.as_deref(), cursor.as_deref()))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                mark(Err(format!("can't run journalctl: {e}")));
                tokio::time::sleep(Duration::from_secs(30)).await;
                continue;
            }
        };
        tracing::info!("following the {which} journal");
        mark(Ok(()));
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut stderr = child.stderr.take().unwrap();
        let mut beat = tokio::time::interval(Duration::from_secs(5));
        let mut unsaved: Option<String> = None;
        let save = |hub: &Hub, c: &mut Option<String>| {
            if let Some(c) = c.take() {
                let _ = hub.store().set_meta(&cursor_key(&which), &c);
            }
        };
        loop {
            tokio::select! {
                line = lines.next_line() => match line {
                    Ok(Some(l)) => {
                        if let Some(entry) = journal::parse_line(&l) {
                            if let Some(ev) = entry.event.filter(|e| fresh_enough(e.at, now_unix())) {
                                hub.record_error(&ev);
                            }
                            if entry.cursor.is_some() {
                                unsaved = entry.cursor;
                            }
                        }
                    }
                    _ => break,
                },
                _ = beat.tick() => {
                    save(&hub, &mut unsaved);
                    mark(Ok(()));
                }
            }
        }
        save(&hub, &mut unsaved);
        let mut err = String::new();
        let _ = stderr.read_to_string(&mut err).await;
        let status = child.wait().await.ok();
        let why = err
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("journalctl stopped ({status:?})"));
        tracing::warn!("{which} journal: {why}");
        mark(Err(why));
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collect::tests::wait_for;
    use crate::config::Config;

    #[test]
    fn old_journal_history_is_skipped() {
        assert!(fresh_enough(1000, 1000));
        assert!(fresh_enough(100_000 - MAX_BACKLOG_SECS, 100_000));
        assert!(!fresh_enough(0, MAX_BACKLOG_SECS + 1));
        assert!(
            fresh_enough(2000, 1000),
            "clock skew into the future is kept"
        );
    }

    #[tokio::test]
    async fn journal_lines_become_grouped_errors_and_cursor_is_saved() {
        let d = std::env::temp_dir().join(format!("walldeck-fakejournal-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let script = d.join("journalctl");
        let line = |msg: &str, cur: &str, pri: &str| {
            format!(
                r#"{{"MESSAGE":"{msg}","PRIORITY":"{pri}","_HOSTNAME":"rhel","_SYSTEMD_UNIT":"nginx.service","__REALTIME_TIMESTAMP":"{}000000","__CURSOR":"{cur}"}}"#,
                now_unix()
            )
        };
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$@\" > {args}\ncat <<'EOF'\n{}\n{}\n{}\nEOF\nsleep 30\n",
                line("worker 1 died", "c1", "3"),
                line("worker 2 died", "c2", "3"),
                line("just info", "c3", "6"),
                args = d.join("args").display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let hub = Hub::new(Config::default(), false);
        let t = tokio::spawn(follow_journal(
            hub.clone(),
            "local".into(),
            None,
            script.display().to_string(),
        ));
        let s = wait_for(&hub, "an error group", |s| {
            s.errors.active_count == 1 && s.errors.active[0].count == 2
        })
        .await;
        assert_eq!(s.errors.active[0].template, "worker # died");
        assert_eq!(s.errors.active[0].host, "rhel");
        assert!(s.sources["errors:local"].last_ok.is_some());
        // the cursor is saved within a heartbeat (5 s)
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        while hub.store().meta("journal_cursor:local").unwrap().as_deref() != Some("c3") {
            assert!(tokio::time::Instant::now() < deadline, "cursor never saved");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        t.abort();
        let args = std::fs::read_to_string(d.join("args")).unwrap();
        assert!(
            args.contains("--lines=0"),
            "first run starts from now: {args}"
        );
    }
}
