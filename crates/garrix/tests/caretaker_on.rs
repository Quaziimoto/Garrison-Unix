// SPDX-License-Identifier: GPL-3.0-or-later
//! `garrix caretaker-on` turns the caretaker on in the config file.
use garrix_core::config::Config;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("garrix-caretaker-on-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn garrix(args: &[&str], file: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_garrix"))
        .args(args)
        .arg("-c")
        .arg(file)
        .output()
        .unwrap()
}

fn starter(dir: &Path) -> PathBuf {
    let f = dir.join("garrix.toml");
    let out = garrix(&["init", "--starter"], &f);
    assert!(out.status.success(), "{out:?}");
    f
}

#[test]
fn caretaker_on_adds_the_section() {
    let dir = tmp("adds");
    let f = starter(&dir);
    assert!(!Config::load(&f).unwrap().caretaker.enabled);
    let out = garrix(&["caretaker-on"], &f);
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("(fixes are off)"), "{stdout}");
    let c = Config::load(&f).unwrap();
    assert!(c.caretaker.enabled);
    assert!(!c.caretaker.fixes);
    assert!(dir.join("garrix.toml.bak").exists());
}

#[test]
fn caretaker_on_keeps_other_settings() {
    let dir = tmp("keeps");
    let f = starter(&dir);
    let text = std::fs::read_to_string(&f)
        .unwrap()
        .replace("fixes = false", "fixes = true")
        .replace("max_minutes = 5", "max_minutes = 3")
        .replace("http://127.0.0.1:8081", "http://127.0.0.1:9999");
    std::fs::write(&f, text).unwrap();
    let out = garrix(&["caretaker-on"], &f);
    assert!(out.status.success(), "{out:?}");
    assert!(
        String::from_utf8(out.stdout)
            .unwrap()
            .contains("(fixes are on)")
    );
    let c = Config::load(&f).unwrap().caretaker;
    assert!(c.enabled);
    assert!(c.fixes);
    assert_eq!(c.max_minutes, 3);
    assert_eq!(c.model_url, "http://127.0.0.1:9999");
}

#[test]
fn caretaker_on_twice_is_the_same() {
    let dir = tmp("twice");
    let f = starter(&dir);
    assert!(garrix(&["caretaker-on"], &f).status.success());
    let first = Config::load(&f).unwrap();
    assert!(garrix(&["caretaker-on"], &f).status.success());
    assert_eq!(Config::load(&f).unwrap(), first);
}

#[test]
fn caretaker_on_bad_config_fails() {
    let dir = tmp("bad");
    let f = dir.join("garrix.toml");
    std::fs::write(&f, "this is [not toml").unwrap();
    let out = garrix(&["caretaker-on"], &f);
    assert!(!out.status.success());
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "this is [not toml");
}

#[test]
fn caretaker_on_when_already_on_saves_nothing() {
    let dir = tmp("already");
    let f = starter(&dir);
    assert!(garrix(&["caretaker-on"], &f).status.success());
    let bak = std::fs::read(dir.join("garrix.toml.bak")).unwrap();
    let text = std::fs::read(&f).unwrap();
    let out = garrix(&["caretaker-on"], &f);
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("caretaker on in"), "{stdout}");
    assert!(stdout.contains("(fixes are off)"), "{stdout}");
    // the user's original stays in .bak, and the file isn't rewritten
    assert!(
        std::fs::read(dir.join("garrix.toml.bak")).unwrap() == bak,
        ".bak was rewritten"
    );
    assert!(
        std::fs::read(&f).unwrap() == text,
        "the config was rewritten"
    );
}
