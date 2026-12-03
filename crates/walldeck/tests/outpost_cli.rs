// SPDX-License-Identifier: GPL-3.0-or-later
//! Runs the built binary as `walldeck outpost`, the way the forced ssh command does.
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use walldeck_core::outpost::protocol::{MAX_REQUEST_BYTES, Response};

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("walldeck-outpost-cli-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Feed `stdin` to `walldeck outpost`; returns its one stdout line, parsed.
fn outpost(tag: &str, stdin: &[u8]) -> Response {
    let dir = tmp(tag);
    let mut child = Command::new(env!("CARGO_BIN_EXE_walldeck"))
        .arg("outpost")
        .env("WALLDECK_OUTPOST_POLICY", dir.join("outpost.toml"))
        .env("WALLDECK_OUTPOST_LEDGER", dir.join("ledger.json"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // the outpost may stop reading early; a broken pipe here is fine
    let _ = child.stdin.take().unwrap().write_all(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "exit {:?}", out.status);
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text.lines().count(), 1, "exactly one line: {text:?}");
    assert!(text.ends_with('\n'));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text:?}"))
}

fn kind(r: &Response) -> String {
    let v = serde_json::to_value(r.refused.as_ref().expect("refused")).unwrap();
    v["kind"].as_str().unwrap().to_string()
}

#[test]
fn unknown_tool_is_refused() {
    let r = outpost("unknown", br#"{"tool":"reboot"}"#);
    assert!(!r.ok);
    assert_eq!(kind(&r), "unknown_tool");
}

#[test]
fn logs_runs() {
    let r = outpost("logs", br#"{"tool":"logs","args":{"since_minutes":5}}"#);
    let have_journalctl = Command::new("journalctl")
        .arg("--version")
        .stdout(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if have_journalctl {
        assert!(r.ok, "{r:?}");
        assert!(r.data.is_some());
    } else {
        assert!(r.error.is_some(), "{r:?}");
    }
}

#[test]
fn garbage_and_huge_input_still_get_one_json_line() {
    for (tag, input) in [
        ("empty", Vec::new()),
        ("garbage", b"\xff\x00not json".to_vec()),
        ("huge", vec![b' '; MAX_REQUEST_BYTES * 64]),
    ] {
        let r = outpost(tag, &input);
        assert!(!r.ok);
        assert_eq!(kind(&r), "bad_request", "{tag}");
    }
}

#[test]
fn outpost_gives_up_on_silent_stdin() {
    let dir = tmp("silent");
    let mut child = Command::new(env!("CARGO_BIN_EXE_walldeck"))
        .arg("outpost")
        .env("WALLDECK_OUTPOST_POLICY", dir.join("outpost.toml"))
        .env("WALLDECK_OUTPOST_LEDGER", dir.join("ledger.json"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // held open and never written
    let stdin = child.stdin.take().unwrap();
    let started = std::time::Instant::now();
    let deadline = std::time::Duration::from_secs(12);
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break Some(s);
        }
        if started.elapsed() > deadline {
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
        panic!("still waiting for stdin after {deadline:?}");
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "exit {:?}", out.status);
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text.lines().count(), 1, "exactly one line: {text:?}");
    let r: Response = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text:?}"));
    assert!(!r.ok);
    let err = r.error.expect("an error");
    assert!(err.contains("no request within 10 s"), "{err}");
}

/// As root the outpost ignores the env overrides and uses the real policy and
/// ledger, so a fix request here would really run: tests that send one skip.
fn running_as_root(test: &str) -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    let root = unsafe { libc::geteuid() } == 0;
    if root {
        eprintln!("{test}: skipped as root (it would run a real fix on this machine)");
    }
    root
}

#[test]
fn broken_policy_refuses_fixes() {
    if running_as_root("broken_policy_refuses_fixes") {
        return;
    }
    let dir = tmp("policy");
    std::fs::write(dir.join("outpost.toml"), "fixes = \"maybe\"\n").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_walldeck"))
        .arg("outpost")
        .env("WALLDECK_OUTPOST_POLICY", dir.join("outpost.toml"))
        .env("WALLDECK_OUTPOST_LEDGER", dir.join("ledger.json"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(br#"{"tool":"vacuum_journal"}"#)
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let r: Response = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(kind(&r), "policy_broken");
    assert!(!dir.join("ledger.json").exists(), "nothing recorded");
}

/// `walldeck outpost-call` with a config that has one outpost host; never reaches ssh here.
fn outpost_call(tag: &str, args: &[&str]) -> (bool, String) {
    let dir = tmp(tag);
    let cfg = dir.join("walldeck.toml");
    std::fs::write(
        &cfg,
        "[[host]]\nname = \"rhel\"\naddress = \"192.0.2.1\"\noutpost = true\n[[host]]\nname = \"nas\"\n",
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_walldeck"))
        .arg("--config")
        .arg(&cfg)
        .arg("outpost-call")
        .args(args)
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn outpost_call_catches_mistakes_before_ssh() {
    let (ok, err) = outpost_call("typo", &["rhel", "overveiw"]);
    assert!(!ok);
    assert!(err.contains("overveiw"), "{err}");
    let (ok, err) = outpost_call("badargs", &["rhel", "restart_unit", "{\"unit\":\"-x\"}"]);
    assert!(!ok);
    assert!(err.contains("not valid"), "{err}");
    let (ok, err) = outpost_call("notjson", &["rhel", "logs", "{unit}"]);
    assert!(!ok);
    assert!(err.contains("JSON"), "{err}");
    let (ok, err) = outpost_call("nohost", &["ghost", "overview"]);
    assert!(!ok);
    assert!(err.contains("ghost") && err.contains("rhel"), "{err}");
    assert!(!err.contains("nas"), "only outpost hosts are listed: {err}");
}
