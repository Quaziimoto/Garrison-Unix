// SPDX-License-Identifier: GPL-3.0-or-later
//! The four fixes, and [`handle`], the one entry point from request bytes to a response.
//!
//! Every fix passes the local policy, then the rate-limit ledger, before the
//! program that changes the machine runs. Programs and their argv are fixed;
//! request data reaches them only as one already validated unit name.
//! `restart_unit` and `start_job` first resolve that name with systemd and act on
//! the unit's `Id`, so an alias cannot get past the deny list or the rate limit.
//! `done` is true only when that program ran, finished in time and exited 0.
//! `restart_unit` and `start_job` report that `Id` as `unit`.
use std::io;
use std::path::Path;
use std::time::Duration;

use serde_json::{Map, Value};

use super::exec::{Exec, Output};
use super::ledger;
use super::policy::{Loaded, Policy};
use super::protocol::{Refusal, Request, Response, parse_request, unit_name};
use super::read::{self, APT_CACHE, DNF_CACHE, PACMAN_CACHE, args};
use crate::metrics;

const PROBE: Duration = Duration::from_secs(10);
const RESTART: Duration = Duration::from_secs(60);
const START: Duration = Duration::from_secs(30);
const VACUUM: Duration = Duration::from_secs(60);
const CLEAN: Duration = Duration::from_secs(120);
const OS_RELEASE: &str = "/etc/os-release";
/// Most stderr characters put in a report.
const MAX_STDERR_CHARS: usize = 2000;

/// Parse, check and carry out one request.
///
/// Read-only tools run even when the policy file is broken; fixes do not.
pub async fn handle(
    bytes: &[u8],
    policy: &Loaded,
    ledger: &Path,
    exec: &impl Exec,
    now: u64,
) -> Response {
    let req = match parse_request(bytes) {
        Ok(r) => r,
        Err(r) => return Response::refused(r),
    };
    if !req.is_fix() {
        return match read::run_read(&req, exec).await {
            Ok(v) => Response::data(v),
            Err(e) => Response::error(e),
        };
    }
    let policy = match policy {
        Loaded::Ok(p) => p,
        Loaded::Broken(m) => return Response::refused(Refusal::PolicyBroken(m.clone())),
    };
    match run_fix(&req, policy, ledger, exec, now).await {
        Ok(v) => Response::data(v),
        Err(r) => Response::refused(r),
    }
}

/// Carry out one fix: policy check, then `ledger::take`, then the program.
///
/// A fix whose program runs but fails (or times out) is `Ok` with
/// `done: false`; the attempt still counts against the rate limit.
pub async fn run_fix(
    req: &Request,
    policy: &Policy,
    ledger: &Path,
    exec: &impl Exec,
    now: u64,
) -> Result<Value, Refusal> {
    match req {
        // Re-checked here too: `run_fix` is public and must not trust its caller.
        Request::RestartUnit { unit } => {
            restart_unit(&unit_name(unit)?, policy, ledger, exec, now).await
        }
        Request::VacuumJournal => vacuum_journal(policy, ledger, exec, now).await,
        Request::CleanPackageCache => {
            clean_package_cache_in(policy, ledger, exec, now, || {
                std::fs::read_to_string(OS_RELEASE)
            })
            .await
        }
        Request::StartJob { unit } => start_job(&unit_name(unit)?, policy, ledger, exec, now).await,
        Request::Overview
        | Request::UnitStatus { .. }
        | Request::Logs { .. }
        | Request::TopProcesses
        | Request::DiskUsage { .. }
        | Request::CleanupEstimate => {
            Err(Refusal::BadRequest(format!("{} is not a fix", req.name())))
        }
    }
}

/// Record the attempt in the ledger; call once the request is allowed, before
/// any program that only serves the report (such as a "before" size probe).
fn take(req: &Request, ledger: &Path, now: u64) -> Result<(), Refusal> {
    let (key, limit) = ledger::limit_for(req)
        .ok_or_else(|| Refusal::BadRequest(format!("{} has no rate limit", req.name())))?;
    ledger::take(ledger, &key, limit, now)
}

/// The fix program's result, as report fields.
enum Ran {
    /// The program is not installed (`NotFound`, or exit 127).
    Missing,
    /// It could not be started for another reason.
    Failed(String),
    /// It ran (it may still have failed or timed out).
    Finished(Output),
}

impl Ran {
    fn done(&self) -> bool {
        matches!(self, Ran::Finished(o) if o.code == 0 && !o.timed_out)
    }

    /// `done`, plus `exit`, `timed_out` and `stderr` / `reason` when not done.
    fn report(&self, program: &str) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("done".into(), self.done().into());
        match self {
            Ran::Missing => {
                m.insert("reason".into(), format!("{program} not installed").into());
            }
            Ran::Failed(e) => {
                m.insert(
                    "reason".into(),
                    format!("could not run {program}: {e}").into(),
                );
            }
            Ran::Finished(o) => {
                m.insert("exit".into(), o.code.into());
                m.insert("timed_out".into(), o.timed_out.into());
                if !self.done() {
                    let stderr: String = o.stderr.trim().chars().take(MAX_STDERR_CHARS).collect();
                    m.insert("stderr".into(), stderr.into());
                }
            }
        }
        m
    }
}

async fn run_fix_program(exec: &impl Exec, program: &str, a: &[String], t: Duration) -> Ran {
    match exec.run(program, a, t).await {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ran::Missing,
        Err(e) => Ran::Failed(e.to_string()),
        Ok(o) if o.code == 127 => Ran::Missing,
        Ok(o) => Ran::Finished(o),
    }
}

/// `systemctl <verb> <unit>` argv.
fn unit_args(head: &[&str], unit: &str) -> Vec<String> {
    let mut a = args(head);
    a.push(unit.to_string());
    a
}

/// The unit systemd means by a requested name: its `Id`, after every deny check.
///
/// In order: fixes off, then the requested name on the deny list (both before
/// anything runs), then `systemctl show -p Id -p Names --value -- <unit>`, then
/// the deny list against the `Id` and each of the `Names`. A probe that fails,
/// times out or gives no usable `Id` is a denial: the safe side.
async fn resolve_unit(unit: &str, policy: &Policy, exec: &impl Exec) -> Result<String, Refusal> {
    if !policy.fixes {
        return Err(Refusal::FixesOff);
    }
    if policy.denied(unit) {
        return Err(Refusal::Denied(format!(
            "{unit} is on the deny list for this machine"
        )));
    }
    let unresolved = |why: String| {
        Refusal::Denied(format!(
            "the unit name {unit} could not be resolved ({why})"
        ))
    };
    let probe = unit_args(&["show", "-p", "Id", "-p", "Names", "--value", "--"], unit);
    let out = match exec.run("systemctl", &probe, PROBE).await {
        Err(e) => return Err(unresolved(e.to_string())),
        Ok(o) if o.timed_out => return Err(unresolved("systemctl timed out".into())),
        Ok(o) if o.code != 0 => return Err(unresolved(format!("systemctl exited {}", o.code))),
        Ok(o) => o,
    };
    // systemd prints the values in its own order: Id, then the space-separated Names.
    let mut lines = out.stdout.lines();
    let id = lines.next().unwrap_or_default().trim();
    if id.is_empty() {
        return Err(unresolved("no Id".into()));
    }
    // The Id goes into argv, so it must be one plain unit name, as a request's is.
    let id = match unit_name(id) {
        Ok(n) if n == id => n,
        _ => return Err(unresolved(format!("unexpected Id {id:?}"))),
    };
    let names: Vec<&str> = lines.flat_map(str::split_whitespace).collect();
    if let Some(hit) = std::iter::once(id.as_str())
        .chain(names)
        .find(|n| policy.denied(n))
    {
        return Err(Refusal::Denied(format!(
            "{unit} is {hit}, which is on the deny list for this machine"
        )));
    }
    Ok(id)
}

async fn restart_unit(
    unit: &str,
    policy: &Policy,
    ledger: &Path,
    exec: &impl Exec,
    now: u64,
) -> Result<Value, Refusal> {
    let id = resolve_unit(unit, policy, exec).await?;
    // Exit 0 means failed. Anything else, including a probe that could not
    // run, counts as "not failed", which needs restart_allow: the safe side.
    let failed = matches!(
        exec.run("systemctl", &unit_args(&["is-failed", "--quiet"], &id), PROBE).await,
        Ok(o) if o.code == 0 && !o.timed_out
    );
    // restart_allow may name the unit as asked or by its Id
    policy
        .may_restart(unit, failed)
        .or_else(|e| policy.may_restart(&id, failed).map_err(|_| e))?;
    take(&Request::RestartUnit { unit: id.clone() }, ledger, now)?;
    let ran = run_fix_program(exec, "systemctl", &unit_args(&["restart"], &id), RESTART).await;
    let mut m = ran.report("systemctl");
    m.insert("unit".into(), id.clone().into());
    m.insert("was_failed".into(), failed.into());
    let active_after = match exec
        .run("systemctl", &unit_args(&["is-active"], &id), PROBE)
        .await
    {
        Ok(o) if !o.timed_out && !o.stdout.trim().is_empty() => Some(o.stdout.trim().to_string()),
        _ => None,
    };
    m.insert("active_after".into(), active_after.into());
    Ok(Value::Object(m))
}

async fn vacuum_journal(
    policy: &Policy,
    ledger: &Path,
    exec: &impl Exec,
    now: u64,
) -> Result<Value, Refusal> {
    if !policy.fixes {
        return Err(Refusal::FixesOff);
    }
    // the ledger first: a refused request runs nothing, not even the probe
    take(&Request::VacuumJournal, ledger, now)?;
    let before = read::journal_bytes(exec).await.ok();
    let a = vec![format!("--vacuum-size={}", policy.journal_floor)];
    let ran = run_fix_program(exec, "journalctl", &a, VACUUM).await;
    let mut m = ran.report("journalctl");
    let after = read::journal_bytes(exec).await.ok();
    m.insert("journal_bytes_before".into(), before.into());
    m.insert("journal_bytes_after".into(), after.into());
    Ok(Value::Object(m))
}

/// Package manager families the cleanup knows.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Family {
    Arch,
    Rhel,
    Debian,
}

impl Family {
    /// From `/etc/os-release` text: `ID` first, then each `ID_LIKE` entry.
    fn detect(os_release: &str) -> Option<Family> {
        let (id, like) = metrics::os_release_ids(os_release.lines());
        id.into_iter()
            .chain(like)
            .find_map(|name| match name.as_str() {
                "arch" => Some(Family::Arch),
                "rhel" | "fedora" | "centos" => Some(Family::Rhel),
                "debian" | "ubuntu" => Some(Family::Debian),
                _ => None,
            })
    }

    /// (program, argv, cache directory)
    fn command(self) -> (&'static str, &'static [&'static str], &'static str) {
        match self {
            Family::Arch => ("paccache", &["-rk2"], PACMAN_CACHE),
            Family::Rhel => ("dnf", &["clean", "packages"], DNF_CACHE),
            Family::Debian => ("apt-get", &["clean"], APT_CACHE),
        }
    }
}

/// `clean_package_cache` with the `/etc/os-release` read passed in, so tests
/// do not depend on the host.
async fn clean_package_cache_in(
    policy: &Policy,
    ledger: &Path,
    exec: &impl Exec,
    now: u64,
    os_release: impl FnOnce() -> io::Result<String>,
) -> Result<Value, Refusal> {
    if !policy.fixes {
        return Err(Refusal::FixesOff);
    }
    let family = match os_release() {
        Ok(text) => {
            Family::detect(&text).ok_or_else(|| Refusal::Denied("unknown distribution".into()))?
        }
        Err(e) => {
            return Err(Refusal::Denied(format!(
                "unknown distribution (could not read {OS_RELEASE}: {e})"
            )));
        }
    };
    let (program, argv, dir) = family.command();
    // the ledger first: a refused request runs nothing, not even the probe
    take(&Request::CleanPackageCache, ledger, now)?;
    let before = read::dir_bytes(exec, dir).await.ok();
    let ran = run_fix_program(exec, program, &args(argv), CLEAN).await;
    let mut m = ran.report(program);
    if matches!(ran, Ran::Missing) && family == Family::Arch {
        m.insert(
            "reason".into(),
            "paccache not installed (pacman-contrib)".into(),
        );
    }
    let after = read::dir_bytes(exec, dir).await.ok();
    m.insert("bytes_before".into(), before.into());
    m.insert("bytes_after".into(), after.into());
    Ok(Value::Object(m))
}

async fn start_job(
    unit: &str,
    policy: &Policy,
    ledger: &Path,
    exec: &impl Exec,
    now: u64,
) -> Result<Value, Refusal> {
    let id = resolve_unit(unit, policy, exec).await?;
    // start_allow may name the unit as asked or by its Id
    policy
        .may_start(unit)
        .or_else(|e| policy.may_start(&id).map_err(|_| e))?;
    take(&Request::StartJob { unit: id.clone() }, ledger, now)?;
    let ran = run_fix_program(
        exec,
        "systemctl",
        &unit_args(&["start", "--no-block"], &id),
        START,
    )
    .await;
    let mut m = ran.report("systemctl");
    m.insert("unit".into(), id.into());
    m.insert("started".into(), ran.done().into());
    Ok(Value::Object(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outpost::exec::{FakeExec, Output};
    use crate::outpost::policy::{Loaded, Policy};
    use crate::outpost::protocol::{Refusal, Request};
    use std::path::PathBuf;

    const SAMPLE: &str = include_str!("../../tests/fixtures/metrics_sample.txt");
    const NOW: u64 = 1_000_000;

    fn ledger(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("outpost-fix-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("ledger.json")
    }

    fn restart(unit: &str) -> Request {
        Request::RestartUnit { unit: unit.into() }
    }

    fn argv(fake: &FakeExec) -> Vec<String> {
        fake.calls()
            .into_iter()
            .map(|(p, a)| format!("{p} {}", a.join(" ")))
            .collect()
    }

    const SHOW: &str = "systemctl show -p Id -p Names --value --";

    /// Script the unit-name probe: systemd answers `id`, then `names`.
    fn resolves(fake: FakeExec, id: &str, names: &str) -> FakeExec {
        fake.on(
            "systemctl",
            &["show", "-p", "Id"],
            Output::ok(0, &format!("{id}\n{names}\n")),
        )
    }

    fn ran(fake: &FakeExec, program: &str, first_arg: &str) -> usize {
        fake.calls()
            .iter()
            .filter(|(p, a)| p == program && a.first().is_some_and(|x| x == first_arg))
            .count()
    }

    #[tokio::test]
    async fn restart_failed_unit_runs_and_reports() {
        let fake = FakeExec::new()
            .on("systemctl", &["is-failed"], Output::ok(0, ""))
            .on("systemctl", &["restart"], Output::ok(0, ""))
            .on("systemctl", &["is-active"], Output::ok(0, "active\n"));
        let fake = resolves(fake, "x.service", "x.service");
        let p = ledger("restart-ok");
        let v = run_fix(&restart("x.service"), &Policy::default(), &p, &fake, NOW)
            .await
            .unwrap();
        assert_eq!(v["done"], true);
        assert_eq!(v["active_after"], "active");
        assert_eq!(
            argv(&fake),
            [
                &format!("{SHOW} x.service"),
                "systemctl is-failed --quiet x.service",
                "systemctl restart x.service",
                "systemctl is-active x.service",
            ]
        );
    }

    #[tokio::test]
    async fn restart_running_unlisted_is_denied_and_not_counted() {
        let fake = FakeExec::new()
            .on("systemctl", &["is-failed"], Output::ok(1, ""))
            .on("systemctl", &["is-failed"], Output::ok(0, ""))
            .on("systemctl", &["restart"], Output::ok(0, ""))
            .on("systemctl", &["is-active"], Output::ok(0, "active\n"));
        let fake = resolves(fake, "x.service", "x.service");
        let p = ledger("restart-denied");
        let pol = Policy::default();
        let r = run_fix(&restart("x.service"), &pol, &p, &fake, NOW).await;
        assert!(matches!(r, Err(Refusal::Denied(_))), "{r:?}");
        assert_eq!(ran(&fake, "systemctl", "restart"), 0);
        for t in [NOW + 1, NOW + 2] {
            let v = run_fix(&restart("x.service"), &pol, &p, &fake, t)
                .await
                .unwrap();
            assert_eq!(v["done"], true);
        }
        assert_eq!(ran(&fake, "systemctl", "restart"), 2);
    }

    #[tokio::test]
    async fn run_fix_rejects_unvalidated_unit() {
        let fake = FakeExec::new().on("systemctl", &[], Output::ok(0, ""));
        let p = ledger("bad-unit");
        let r = run_fix(&restart("--now"), &Policy::default(), &p, &fake, NOW).await;
        assert!(matches!(r, Err(Refusal::BadRequest(_))), "{r:?}");
        assert!(fake.calls().is_empty());
    }

    #[tokio::test]
    async fn denied_unit_runs_nothing() {
        let fake = FakeExec::new().on("systemctl", &[], Output::ok(0, ""));
        let p = ledger("restart-builtin");
        let r = run_fix(&restart("sshd.service"), &Policy::default(), &p, &fake, NOW).await;
        assert!(matches!(r, Err(Refusal::Denied(_))), "{r:?}");
        assert!(fake.calls().is_empty());
    }

    #[tokio::test]
    async fn alias_of_a_denied_unit_is_denied() {
        // on the deny list by its own name: nothing runs, not even the probe
        let fake = FakeExec::new().on("systemctl", &[], Output::ok(0, "")).on(
            "systemctl",
            &["show", "-p", "Id"],
            Output::ok(
                0,
                "getty@tty2.service\ngetty@tty2.service autovt@tty2.service\n",
            ),
        );
        let p = ledger("alias-autovt");
        let r = run_fix(&restart("autovt@tty2"), &Policy::default(), &p, &fake, NOW).await;
        assert!(matches!(r, Err(Refusal::Denied(_))), "{r:?}");
        assert!(fake.calls().is_empty());
        // an alias the list does not name, for a unit it does: denied after the probe
        for (asked, id, names) in [
            (
                "network-manager",
                "NetworkManager.service",
                "NetworkManager.service network-manager.service",
            ),
            ("console", "getty@tty2.service", "getty@tty2.service"),
            // only one of the other Names is denied
            ("odd", "odd.service", "odd.service sshd.service"),
        ] {
            let fake = resolves(
                FakeExec::new().on("systemctl", &[], Output::ok(0, "")),
                id,
                names,
            );
            let pol = Policy {
                restart_allow: vec![format!("{asked}.service")],
                start_allow: vec![format!("{asked}.service")],
                ..Policy::default()
            };
            for req in [restart(asked), Request::StartJob { unit: asked.into() }] {
                let r = run_fix(&req, &pol, &p, &fake, NOW).await;
                assert!(
                    matches!(&r, Err(Refusal::Denied(m)) if m.contains("deny list")),
                    "{asked}: {r:?}"
                );
            }
            assert_eq!(
                argv(&fake),
                [
                    format!("{SHOW} {asked}.service"),
                    format!("{SHOW} {asked}.service")
                ],
                "only the probe ran"
            );
        }
        assert!(!p.exists(), "nothing recorded");
    }

    #[tokio::test]
    async fn unresolvable_unit_is_denied() {
        let slow = Output {
            code: -1,
            timed_out: true,
            ..Output::default()
        };
        for (tag, reply) in [
            ("exit 1", Some(Output::ok(1, "x.service\nx.service\n"))),
            ("timed out", Some(slow)),
            ("no Id", Some(Output::ok(0, "\n\n"))),
            ("odd Id", Some(Output::ok(0, "x.service y.service\n"))),
            ("not installed", None),
        ] {
            let mut fake = FakeExec::new()
                .on("systemctl", &["is-failed"], Output::ok(0, ""))
                .on("systemctl", &["restart"], Output::ok(0, ""))
                .on("systemctl", &["start"], Output::ok(0, ""));
            if let Some(reply) = reply {
                fake = fake.on("systemctl", &["show", "-p", "Id"], reply);
            }
            let pol = Policy {
                start_allow: vec!["x.service".into()],
                ..Policy::default()
            };
            let p = ledger("unresolved");
            for req in [
                restart("x.service"),
                Request::StartJob {
                    unit: "x.service".into(),
                },
            ] {
                let r = run_fix(&req, &pol, &p, &fake, NOW).await;
                assert!(
                    matches!(&r, Err(Refusal::Denied(m)) if m.contains("could not be resolved")),
                    "{tag}: {r:?}"
                );
            }
            assert_eq!(fake.calls().len(), 2, "{tag}: only the probe ran");
            assert!(!p.exists(), "{tag}: nothing recorded");
        }
    }

    #[tokio::test]
    async fn two_names_for_one_unit_share_a_rate_limit() {
        let fake = FakeExec::new()
            .on("systemctl", &["is-failed"], Output::ok(0, ""))
            .on("systemctl", &["restart"], Output::ok(0, ""))
            .on("systemctl", &["is-active"], Output::ok(0, "active\n"));
        let both = "nginx.service web.service";
        let fake = resolves(fake, "nginx.service", both);
        let fake = resolves(fake, "nginx.service", both);
        let fake = resolves(fake, "nginx.service", both);
        let pol = Policy::default();
        let p = ledger("alias-limit");
        for (t, asked) in [(NOW, "nginx"), (NOW + 1, "web")] {
            let v = run_fix(&restart(asked), &pol, &p, &fake, t).await.unwrap();
            assert_eq!(v["done"], true, "{asked}");
        }
        let r = run_fix(&restart("web"), &pol, &p, &fake, NOW + 2).await;
        assert!(matches!(r, Err(Refusal::RateLimited { .. })), "{r:?}");
        assert_eq!(ran(&fake, "systemctl", "restart"), 2);
        // every command acted on the Id, never on the alias
        assert!(
            argv(&fake)
                .iter()
                .filter(|c| !c.starts_with(SHOW))
                .all(|c| c.ends_with(" nginx.service")),
            "{:?}",
            argv(&fake)
        );
    }

    #[tokio::test]
    async fn allow_lists_match_the_name_asked_or_the_id() {
        let fake = FakeExec::new().on("systemctl", &["start"], Output::ok(0, ""));
        let fake = resolves(fake, "backup.service", "backup.service nightly.service");
        let fake = resolves(fake, "backup.service", "backup.service nightly.service");
        let p = ledger("alias-allow");
        // listed by the Id, asked by the alias
        let pol = Policy {
            start_allow: vec!["backup.service".into()],
            ..Policy::default()
        };
        let req = Request::StartJob {
            unit: "nightly".into(),
        };
        let v = run_fix(&req, &pol, &p, &fake, NOW).await.unwrap();
        assert_eq!(v["started"], true);
        // listed by the alias, asked by the alias: still starts the Id
        let pol = Policy {
            start_allow: vec!["nightly.service".into()],
            ..Policy::default()
        };
        let v = run_fix(&req, &pol, &p, &fake, NOW + 1).await.unwrap();
        assert_eq!(v["started"], true);
        assert_eq!(
            argv(&fake)
                .into_iter()
                .filter(|c| !c.starts_with(SHOW))
                .collect::<Vec<_>>(),
            [
                "systemctl start --no-block backup.service",
                "systemctl start --no-block backup.service",
            ]
        );
    }

    #[tokio::test]
    async fn restart_reports_resolved_unit() {
        let fake = FakeExec::new()
            .on("systemctl", &["is-failed"], Output::ok(0, ""))
            .on("systemctl", &["restart"], Output::ok(0, ""))
            .on("systemctl", &["is-active"], Output::ok(0, "active\n"));
        let fake = resolves(fake, "nginx.service", "nginx.service");
        let fake = resolves(fake, "nginx.service", "nginx.service web.service");
        let pol = Loaded::Ok(Policy::default());
        let p = ledger("resolved-unit");
        for (t, asked) in [(NOW, "nginx"), (NOW + 1, "web")] {
            let body = format!(r#"{{"tool":"restart_unit","args":{{"unit":"{asked}"}}}}"#);
            let r = handle(body.as_bytes(), &pol, &p, &fake, t).await;
            assert!(r.ok, "{asked}: {r:?}");
            assert_eq!(r.data.unwrap()["unit"], "nginx.service", "{asked}");
        }
        let pol = Policy {
            start_allow: vec!["web.service".into()],
            ..Policy::default()
        };
        let fake = FakeExec::new().on("systemctl", &["start"], Output::ok(0, ""));
        let fake = resolves(fake, "nginx.service", "nginx.service web.service");
        let req = Request::StartJob { unit: "web".into() };
        let v = run_fix(&req, &pol, &p, &fake, NOW).await.unwrap();
        assert_eq!(v["unit"], "nginx.service");
    }

    #[tokio::test]
    async fn rate_limited_request_runs_nothing() {
        let p = ledger("limited-runs-nothing");
        let (key, limit) = crate::outpost::ledger::limit_for(&Request::VacuumJournal).unwrap();
        for t in 0..limit.max as u64 {
            crate::outpost::ledger::take(&p, &key, limit, NOW + t).unwrap();
        }
        let fake = FakeExec::new()
            .on("journalctl", &[], Output::ok(0, "take up 1.0G in\n"))
            .on("du", &[], Output::ok(0, "5\t/var/cache/pacman/pkg\n"));
        let r = run_fix(
            &Request::VacuumJournal,
            &Policy::default(),
            &p,
            &fake,
            NOW + 10,
        )
        .await;
        assert!(matches!(r, Err(Refusal::RateLimited { .. })), "{r:?}");
        assert!(fake.calls().is_empty(), "{:?}", argv(&fake));
        let (key, limit) = crate::outpost::ledger::limit_for(&Request::CleanPackageCache).unwrap();
        for t in 0..limit.max as u64 {
            crate::outpost::ledger::take(&p, &key, limit, NOW + t).unwrap();
        }
        let r = clean_package_cache_in(&Policy::default(), &p, &fake, NOW + 10, || {
            Ok("ID=arch\n".into())
        })
        .await;
        assert!(matches!(r, Err(Refusal::RateLimited { .. })), "{r:?}");
        assert!(fake.calls().is_empty(), "{:?}", argv(&fake));
    }

    #[tokio::test]
    async fn third_restart_in_an_hour_is_refused() {
        let fake = FakeExec::new()
            .on("systemctl", &["is-failed"], Output::ok(0, ""))
            .on("systemctl", &["restart"], Output::ok(0, ""))
            .on("systemctl", &["is-active"], Output::ok(0, "active\n"));
        let fake = resolves(fake, "x.service", "x.service");
        let p = ledger("restart-limit");
        let pol = Policy::default();
        for t in [NOW, NOW + 10] {
            assert!(
                run_fix(&restart("x.service"), &pol, &p, &fake, t)
                    .await
                    .is_ok()
            );
        }
        let r = run_fix(&restart("x.service"), &pol, &p, &fake, NOW + 20).await;
        assert!(matches!(r, Err(Refusal::RateLimited { .. })), "{r:?}");
        assert_eq!(ran(&fake, "systemctl", "restart"), 2);
    }

    #[tokio::test]
    async fn failed_restart_still_counts() {
        let fake = FakeExec::new()
            .on("systemctl", &["is-failed"], Output::ok(0, ""))
            .on(
                "systemctl",
                &["restart"],
                Output {
                    code: 1,
                    stderr: "Job failed".into(),
                    ..Output::default()
                },
            )
            .on("systemctl", &["is-active"], Output::ok(3, "failed\n"));
        let fake = resolves(fake, "x.service", "x.service");
        let p = ledger("restart-fails");
        let pol = Policy::default();
        let v = run_fix(&restart("x.service"), &pol, &p, &fake, NOW)
            .await
            .unwrap();
        assert_eq!(v["done"], false);
        assert_eq!(v["exit"], 1);
        assert_eq!(v["stderr"], "Job failed");
        assert_eq!(v["active_after"], "failed");
        assert!(
            run_fix(&restart("x.service"), &pol, &p, &fake, NOW + 1)
                .await
                .is_ok()
        );
        let r = run_fix(&restart("x.service"), &pol, &p, &fake, NOW + 2).await;
        assert!(matches!(r, Err(Refusal::RateLimited { .. })), "{r:?}");
    }

    #[tokio::test]
    async fn timed_out_fix_reports_and_counts() {
        let slow = Output {
            code: -1,
            timed_out: true,
            ..Output::default()
        };
        let fake = FakeExec::new()
            .on(
                "journalctl",
                &["--disk-usage"],
                Output::ok(0, "take up 1.0G in\n"),
            )
            .on("journalctl", &["--vacuum-size=500M"], slow);
        let p = ledger("vacuum-timeout");
        let v = run_fix(&Request::VacuumJournal, &Policy::default(), &p, &fake, NOW)
            .await
            .unwrap();
        assert_eq!(v["done"], false);
        assert_eq!(v["timed_out"], true);
        let r = run_fix(
            &Request::VacuumJournal,
            &Policy::default(),
            &p,
            &fake,
            NOW + 60,
        )
        .await;
        assert!(matches!(r, Err(Refusal::RateLimited { .. })), "{r:?}");
    }

    #[tokio::test]
    async fn vacuum_reports_before_and_after() {
        let fake = FakeExec::new()
            .on(
                "journalctl",
                &["--disk-usage"],
                Output::ok(0, "take up 2.0G in\n"),
            )
            .on(
                "journalctl",
                &["--disk-usage"],
                Output::ok(0, "take up 500.0M in\n"),
            )
            .on("journalctl", &["--vacuum-size=1G"], Output::ok(0, ""));
        let pol = Policy {
            journal_floor: "1G".into(),
            ..Policy::default()
        };
        let p = ledger("vacuum-ok");
        let v = run_fix(&Request::VacuumJournal, &pol, &p, &fake, NOW)
            .await
            .unwrap();
        assert_eq!(v["done"], true);
        assert_eq!(v["journal_bytes_before"], 2u64 << 30);
        assert_eq!(v["journal_bytes_after"], 500u64 << 20);
        assert_eq!(
            argv(&fake),
            [
                "journalctl --disk-usage",
                "journalctl --vacuum-size=1G",
                "journalctl --disk-usage",
            ]
        );
    }

    #[tokio::test]
    async fn start_job_runs_no_block() {
        let fake = FakeExec::new().on("systemctl", &["start"], Output::ok(0, ""));
        let fake = resolves(fake, "backup.service", "backup.service");
        let fake = resolves(fake, "other.service", "other.service");
        let pol = Policy {
            start_allow: vec!["backup.service".into()],
            ..Policy::default()
        };
        let p = ledger("start");
        let req = Request::StartJob {
            unit: "backup.service".into(),
        };
        let v = run_fix(&req, &pol, &p, &fake, NOW).await.unwrap();
        assert_eq!(v["done"], true);
        assert_eq!(v["started"], true);
        assert_eq!(
            argv(&fake),
            [
                &format!("{SHOW} backup.service"),
                "systemctl start --no-block backup.service",
            ]
        );
        let other = Request::StartJob {
            unit: "other.service".into(),
        };
        let r = run_fix(&other, &pol, &p, &fake, NOW).await;
        assert!(matches!(r, Err(Refusal::Denied(_))), "{r:?}");
        assert_eq!(ran(&fake, "systemctl", "start"), 1);
        assert_eq!(fake.calls().len(), 3, "{:?}", argv(&fake));
    }

    #[tokio::test]
    async fn fixes_off_blocks_every_fix() {
        let fake = FakeExec::new().on("systemctl", &[], Output::ok(0, ""));
        let pol = Policy {
            fixes: false,
            restart_allow: vec!["x.service".into()],
            start_allow: vec!["x.service".into()],
            ..Policy::default()
        };
        let p = ledger("fixes-off");
        for req in [
            restart("x.service"),
            Request::VacuumJournal,
            Request::CleanPackageCache,
            Request::StartJob {
                unit: "x.service".into(),
            },
        ] {
            let r = run_fix(&req, &pol, &p, &fake, NOW).await;
            assert_eq!(r, Err(Refusal::FixesOff), "{req:?}");
        }
        assert!(fake.calls().is_empty());
        assert!(!p.exists());
    }

    #[tokio::test]
    async fn clean_cache_per_family() {
        for (os, program, args, dir) in [
            ("ID=arch\n", "paccache", "-rk2", "/var/cache/pacman/pkg"),
            (
                "ID=manjaro\nID_LIKE=arch\n",
                "paccache",
                "-rk2",
                "/var/cache/pacman/pkg",
            ),
            (
                "ID=\"rocky\"\nID_LIKE=\"rhel centos fedora\"\n",
                "dnf",
                "clean packages",
                "/var/cache/dnf",
            ),
            ("ID=fedora\n", "dnf", "clean packages", "/var/cache/dnf"),
            (
                "ID=ubuntu\nID_LIKE=debian\n",
                "apt-get",
                "clean",
                "/var/cache/apt/archives",
            ),
            (
                "ID=raspbian\nID_LIKE=debian\n",
                "apt-get",
                "clean",
                "/var/cache/apt/archives",
            ),
        ] {
            let first: Vec<&str> = args.split(' ').collect();
            let fake = FakeExec::new()
                .on("du", &[], Output::ok(0, &format!("9000\t{dir}\n")))
                .on("du", &[], Output::ok(0, &format!("1000\t{dir}\n")))
                .on(program, &first, Output::ok(0, ""));
            let p = ledger("clean-family");
            let v = clean_package_cache_in(&Policy::default(), &p, &fake, NOW, || Ok(os.into()))
                .await
                .unwrap();
            assert_eq!(v["done"], true, "{os}");
            assert_eq!(v["bytes_before"], 9000, "{os}");
            assert_eq!(v["bytes_after"], 1000, "{os}");
            assert_eq!(
                argv(&fake),
                [
                    format!("du -s -B1 -- {dir}"),
                    format!("{program} {args}"),
                    format!("du -s -B1 -- {dir}"),
                ],
                "{os}"
            );
        }
    }

    #[tokio::test]
    async fn unknown_distribution_denied() {
        let fake = FakeExec::new().on("du", &[], Output::ok(0, "1\t/x\n"));
        let p = ledger("clean-unknown");
        for os in [
            Ok("ID=gentoo\n".to_string()),
            Err(std::io::ErrorKind::NotFound.into()),
        ] {
            let r = clean_package_cache_in(&Policy::default(), &p, &fake, NOW, || os).await;
            assert!(
                matches!(&r, Err(Refusal::Denied(m)) if m.contains("unknown distribution")),
                "{r:?}"
            );
        }
        assert!(fake.calls().is_empty());
        assert!(!p.exists());
    }

    #[tokio::test]
    async fn paccache_missing_reported() {
        // paccache is not scripted, so FakeExec answers 127.
        let fake = FakeExec::new().on("du", &[], Output::ok(0, "5\t/var/cache/pacman/pkg\n"));
        let p = ledger("clean-paccache");
        let v =
            clean_package_cache_in(
                &Policy::default(),
                &p,
                &fake,
                NOW,
                || Ok("ID=arch\n".into()),
            )
            .await
            .unwrap();
        assert_eq!(v["done"], false);
        assert_eq!(v["reason"], "paccache not installed (pacman-contrib)");
    }

    #[tokio::test]
    async fn broken_policy_blocks_fixes_not_reads() {
        let fake = FakeExec::new()
            .on("sh", &["-c"], Output::ok(0, SAMPLE))
            .on("systemctl", &["list-units"], Output::ok(0, ""))
            .on("systemctl", &[], Output::ok(0, ""));
        let broken = Loaded::Broken("x".into());
        let p = ledger("broken");
        let r = handle(
            br#"{"tool":"restart_unit","args":{"unit":"nginx"}}"#,
            &broken,
            &p,
            &fake,
            NOW,
        )
        .await;
        let j = serde_json::to_value(&r).unwrap();
        assert_eq!(j["ok"], false);
        assert_eq!(j["refused"]["kind"], "policy_broken");
        assert!(fake.calls().is_empty());
        let r = handle(br#"{"tool":"overview"}"#, &broken, &p, &fake, NOW).await;
        assert!(r.ok, "{r:?}");
        assert_eq!(r.data.unwrap()["mem_total_kb"], 16000000);
    }

    #[tokio::test]
    async fn handle_dispatches_fixes_and_read_errors() {
        let fake = FakeExec::new()
            .on("systemctl", &["is-failed"], Output::ok(0, ""))
            .on("systemctl", &["restart"], Output::ok(0, ""))
            .on("systemctl", &["is-active"], Output::ok(0, "active\n"));
        let fake = resolves(fake, "x.service", "x.service");
        let pol = Loaded::Ok(Policy::default());
        let p = ledger("handle");
        let r = handle(
            br#"{"tool":"restart_unit","args":{"unit":"x"}}"#,
            &pol,
            &p,
            &fake,
            NOW,
        )
        .await;
        assert!(r.ok, "{r:?}");
        assert_eq!(r.data.unwrap()["done"], true);
        // a read whose program fails is an error, not a refusal
        let r = handle(br#"{"tool":"top_processes"}"#, &pol, &p, &fake, NOW).await;
        assert!(!r.ok && r.error.is_some() && r.refused.is_none(), "{r:?}");
    }

    #[tokio::test]
    async fn handle_unknown_tool_has_version() {
        let fake = FakeExec::new();
        let p = ledger("unknown");
        let r = handle(
            br#"{"tool":"reboot"}"#,
            &Loaded::Ok(Policy::default()),
            &p,
            &fake,
            NOW,
        )
        .await;
        let j = serde_json::to_value(&r).unwrap();
        assert_eq!(j["ok"], false);
        assert_eq!(j["refused"]["kind"], "unknown_tool");
        assert_eq!(j["version"], env!("CARGO_PKG_VERSION"));
        assert!(fake.calls().is_empty());
    }
}
