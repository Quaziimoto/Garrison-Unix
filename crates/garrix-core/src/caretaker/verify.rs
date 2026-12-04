// SPDX-License-Identifier: GPL-3.0-or-later
//! Checking after a fix: [`VERIFY_SECS`] after an investigation in which a fix
//! succeeded, Garrix reads again what each fix should have changed and what triggered
//! the incident. An incident closes `fixed` only if every check held; a `fixed` claim
//! with no successful fix, or a fix the repeat guard refused, is `needs_you`.
use serde_json::{Value, json};

use crate::caretaker::investigate::Conclusion;
use crate::caretaker::records::{Action, Outcome, call_target};
use crate::caretaker::toolbox::{Toolbox, cap_to, is_fix_tool, repeat_refusal, repeated};
use crate::config::Config;
use crate::outpost::protocol::unit_name;

/// How long after the investigation the checks run.
pub const VERIFY_SECS: u64 = 60;

/// The diagnosis when the model said `fixed` but no fix succeeded.
pub const NO_FIX: &str = "said fixed, but no fix succeeded";

/// The diagnosis when a fix succeeded but was never checked.
const UNCHECKED: &str = "a fix was made but not checked";

/// Why a [`Check::Unknown`] did not hold.
const UNKNOWN: &str = "could not tell what the fix changed";

/// Most characters of a failed read kept in the diagnosis.
const DETAIL_CHARS: usize = 200;

/// What one successful fix should have changed.
#[derive(Debug, Clone, PartialEq)]
pub enum Check {
    /// After `restart_unit`: the unit is running.
    UnitActive { host: String, unit: String },
    /// After `start_job`: the job is running or ran.
    JobRan { host: String, unit: String },
    /// After `vacuum_journal` or `clean_package_cache`: every disk is below `pct`.
    DiskBelow { host: String, pct: f32 },
    /// A fix whose record does not say what it changed (its arguments were cut, or
    /// it has no host). It never holds: Garrix does not call unchecked work fixed.
    Unknown { tool: String },
    /// A check of what triggered the incident, not of a fix.
    Trigger(Box<Check>),
}

impl Check {
    /// What was checked, for the diagnosis.
    fn what(&self) -> String {
        match self {
            Check::UnitActive { host, unit } => format!("restart of {unit} on {host}"),
            Check::JobRan { host, unit } => format!("start of {unit} on {host}"),
            Check::DiskBelow { host, .. } => format!("disk cleanup on {host}"),
            Check::Unknown { tool } => tool.clone(),
            Check::Trigger(c) => format!("{}, which triggered the incident,", c.target()),
        }
    }

    /// What the check is about: `nginx.service on nas`, `disk on nas`.
    fn target(&self) -> String {
        match self {
            Check::UnitActive { host, unit } | Check::JobRan { host, unit } => {
                format!("{unit} on {host}")
            }
            Check::DiskBelow { host, .. } => format!("disk on {host}"),
            Check::Unknown { tool } => tool.clone(),
            Check::Trigger(c) => c.target(),
        }
    }

    /// Why it did not hold, from the read's data.
    fn detail(&self, data: &Value) -> String {
        let field = |k: &str| data[k].as_str().unwrap_or("missing").to_string();
        match self {
            Check::UnitActive { .. } => format!("ActiveState is {}", field("ActiveState")),
            Check::JobRan { .. } => format!(
                "ActiveState is {}, Result is {}",
                field("ActiveState"),
                field("Result")
            ),
            Check::DiskBelow { pct, .. } => {
                let Some(disks) = data["disks"].as_array().filter(|d| !d.is_empty()) else {
                    return "no disk usage in the answer".into();
                };
                let over: Vec<String> = disks
                    .iter()
                    .filter(|d| !below(d, *pct))
                    .map(|d| {
                        let mount = d["mount"].as_str().unwrap_or("?");
                        match d["used_pct"].as_f64() {
                            Some(u) => format!("{mount} at {u:.0}%"),
                            None => format!("{mount} has no usage"),
                        }
                    })
                    .collect();
                format!("{} (limit {pct:.0}%)", over.join(", "))
            }
            Check::Unknown { .. } => UNKNOWN.into(),
            Check::Trigger(c) => c.detail(data),
        }
    }

    /// The read tool and its arguments; none when there is nothing to read.
    fn read(&self) -> Option<(&'static str, Value)> {
        match self {
            Check::UnitActive { host, unit } | Check::JobRan { host, unit } => {
                Some(("unit_status", json!({"host": host, "unit": unit})))
            }
            Check::DiskBelow { host, .. } => Some(("overview", json!({"host": host}))),
            Check::Unknown { .. } => None,
            Check::Trigger(c) => c.read(),
        }
    }
}

/// The `unit` of a fix call's recorded arguments, as the outpost names it.
fn unit_of(args: &str) -> Option<String> {
    let v: Value = serde_json::from_str(args).ok()?;
    let raw = v["unit"].as_str()?;
    Some(unit_name(raw).unwrap_or_else(|_| raw.to_string()))
}

/// What one of an incident's triggers says should be well again once it is fixed: a
/// service that logged an error is running (a check-in's job has run), and a disk
/// warning is gone. Other triggers say nothing Garrix can read back.
fn trigger_check(trigger: &str, cfg: &Config) -> Option<Check> {
    // "nas is warn: tcp 22 failing (refused), disk / at 91%"
    if let Some((host, reasons)) = trigger.split_once(" is warn: ") {
        let disk = reasons
            .split(", ")
            .any(|r| r.starts_with("disk ") && r.ends_with('%'));
        return (disk && !host.contains(' ')).then(|| Check::DiskBelow {
            host: host.to_string(),
            pct: cfg.thresholds.disk_warn_pct,
        });
    }
    // "error on nas from nginx.service: upstream timed out"
    let rest = trigger
        .strip_prefix("error on ")
        .or_else(|| trigger.strip_prefix("critical on "))?;
    let (host, rest) = rest.split_once(" from ")?;
    let (source, _) = rest.split_once(": ")?;
    if host.contains(' ') || !source.ends_with(".service") || unit_name(source).ok()? != source {
        return None;
    }
    let (host, unit) = (host.to_string(), source.to_string());
    let job = cfg.checkins.iter().any(|c| {
        c.host.as_deref() == Some(host.as_str())
            && c.unit.as_deref().and_then(|u| unit_name(u).ok()) == Some(unit.clone())
    });
    Some(if job {
        Check::JobRan { host, unit }
    } else {
        Check::UnitActive { host, unit }
    })
}

/// One check per distinct successful fix, in the order they were made, then one per
/// trigger that names something to read back and is not already checked. Failed fixes
/// and reads give none; disk checks are one per host. Nothing is checked unless a fix
/// succeeded. A successful fix whose record does not say what it changed gives
/// [`Check::Unknown`], so it fails closed.
pub fn checks(actions: &[Action], triggers: &[String], cfg: &Config) -> Vec<Check> {
    let mut out = fix_checks(actions, cfg);
    if out.is_empty() {
        return out;
    }
    for c in triggers.iter().filter_map(|t| trigger_check(t, cfg)) {
        let wrapped = Check::Trigger(Box::new(c.clone()));
        if !out.contains(&c) && !out.contains(&wrapped) {
            out.push(wrapped);
        }
    }
    out
}

/// The checks of the successful fixes alone.
fn fix_checks(actions: &[Action], cfg: &Config) -> Vec<Check> {
    let mut out: Vec<Check> = Vec::new();
    for a in actions.iter().filter(|a| a.ok && is_fix_tool(&a.tool)) {
        let check = a.host.clone().and_then(|host| match a.tool.as_str() {
            "restart_unit" => unit_of(&a.args).map(|unit| Check::UnitActive { host, unit }),
            "start_job" => unit_of(&a.args).map(|unit| Check::JobRan { host, unit }),
            _ => Some(Check::DiskBelow {
                host,
                pct: cfg.thresholds.disk_warn_pct,
            }),
        });
        let c = check.unwrap_or_else(|| Check::Unknown {
            tool: a.tool.clone(),
        });
        if !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

/// Whether one disk of `overview` is below `pct`; no usage is not below.
fn below(disk: &Value, pct: f32) -> bool {
    disk["used_pct"]
        .as_f64()
        .is_some_and(|u| u < f64::from(pct))
}

/// Whether the check held, from its read tool's JSON. Missing fields do not hold.
pub fn holds(check: &Check, data: &Value) -> bool {
    match check {
        Check::UnitActive { .. } => data["ActiveState"] == "active",
        Check::JobRan { .. } => {
            matches!(data["ActiveState"].as_str(), Some("active" | "activating"))
                || data["Result"] == "success"
        }
        // the outpost's `overview` lists its mounts under `disks`
        Check::DiskBelow { pct, .. } => data["disks"]
            .as_array()
            .is_some_and(|d| !d.is_empty() && d.iter().all(|m| below(m, *pct))),
        Check::Unknown { .. } => false,
        Check::Trigger(c) => holds(c, data),
    }
}

/// Reads each check through `tools`, so every read is logged; the first that does not
/// hold, or whose read fails, is the error.
pub async fn verify(tools: &impl Toolbox, checks: &[Check]) -> Result<(), String> {
    for c in checks {
        let Some((tool, args)) = c.read() else {
            return Err(format!(
                "{} did not hold: {}",
                c.what(),
                c.detail(&Value::Null)
            ));
        };
        let out = tools.call(tool, &args.to_string()).await;
        if !out.ok {
            return Err(format!(
                "{} did not hold: {}",
                c.what(),
                cap_to(out.text, DETAIL_CHARS)
            ));
        }
        let data = serde_json::from_str::<Value>(&out.text).unwrap_or(Value::Null);
        if !holds(c, &data) {
            return Err(format!("{} did not hold: {}", c.what(), c.detail(&data)));
        }
    }
    Ok(())
}

/// The conclusion to close with, from the model's and the incident's actions:
/// - a fix the repeat guard refused makes it `needs_you`, with the guard's reason;
/// - `fixed` needs a successful fix;
/// - a check that did not hold makes any outcome `needs_you`;
/// - a successful fix concluded `no_action` is `fixed` when its checks held, so it
///   is never hidden.
pub fn settle(
    c: Conclusion,
    actions: &[Action],
    verified: Option<Result<(), String>>,
) -> Conclusion {
    let needs_you = |diagnosis: String| Conclusion {
        outcome: Outcome::NeedsYou,
        diagnosis,
        recommendation: c.recommendation.clone(),
    };
    let guard = repeat_refusal();
    if let Some(a) = actions
        .iter()
        .find(|a| !a.ok && is_fix_tool(&a.tool) && a.result == guard)
    {
        let target = call_target(&a.tool, a.host.as_deref(), &a.args);
        return needs_you(format!("{target}: {}", repeated()));
    }
    let any_fix_ok = actions.iter().any(|a| a.ok && is_fix_tool(&a.tool));
    if c.outcome == Outcome::Fixed && !any_fix_ok {
        return needs_you(NO_FIX.into());
    }
    if let Some(Err(e)) = &verified {
        return needs_you(format!("the fix did not hold: {e}"));
    }
    if any_fix_ok && matches!(c.outcome, Outcome::Fixed | Outcome::NoAction) {
        if verified.is_none() {
            return needs_you(UNCHECKED.into());
        }
        return Conclusion {
            outcome: Outcome::Fixed,
            ..c
        };
    }
    c
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::caretaker::records::ActionMode;
    use crate::caretaker::toolbox::{ToolOutcome, repeat_refusal};

    fn action(tool: &str, host: &str, args: Value, ok: bool) -> Action {
        Action {
            id: 0,
            incident: Some(1),
            at: 0,
            mode: ActionMode::Auto,
            tool: tool.into(),
            host: Some(host.into()),
            args: args.to_string(),
            ok,
            result: String::new(),
        }
    }

    fn cfg() -> Config {
        let mut c: Config = toml::from_str("").unwrap();
        c.thresholds.disk_warn_pct = 85.0;
        c
    }

    #[test]
    fn checks_from_actions() {
        let acts = vec![
            action("logs", "nas", json!({"host": "nas"}), true),
            action(
                "restart_unit",
                "nas",
                json!({"host": "nas", "unit": "php"}),
                false,
            ),
            action(
                "restart_unit",
                "nas",
                json!({"host": "nas", "unit": "nginx"}),
                true,
            ),
            action("vacuum_journal", "nas", json!({"host": "nas"}), true),
            action(
                "unit_status",
                "nas",
                json!({"host": "nas", "unit": "nginx"}),
                true,
            ),
            action("vacuum_journal", "nas", json!({"host": "nas"}), true),
            action("clean_package_cache", "nas", json!({"host": "nas"}), true),
            action(
                "start_job",
                "pi",
                json!({"host": "pi", "unit": "backup.service"}),
                true,
            ),
            action("clean_package_cache", "pi", json!({"host": "pi"}), false),
        ];
        assert_eq!(
            checks(&acts, &[], &cfg()),
            vec![
                Check::UnitActive {
                    host: "nas".into(),
                    unit: "nginx.service".into()
                },
                Check::DiskBelow {
                    host: "nas".into(),
                    pct: 85.0
                },
                Check::JobRan {
                    host: "pi".into(),
                    unit: "backup.service".into()
                },
            ]
        );
        assert!(checks(&acts[..2], &[], &cfg()).is_empty());
    }

    #[test]
    fn holds_cases() {
        let unit = Check::UnitActive {
            host: "nas".into(),
            unit: "nginx.service".into(),
        };
        assert!(holds(&unit, &json!({"ActiveState": "active"})));
        assert!(!holds(&unit, &json!({"ActiveState": "failed"})));
        assert!(!holds(&unit, &json!({"ActiveState": "activating"})));
        assert!(!holds(&unit, &json!({})));
        assert!(!holds(&unit, &Value::Null));

        let job = Check::JobRan {
            host: "nas".into(),
            unit: "backup.service".into(),
        };
        assert!(holds(&job, &json!({"ActiveState": "active"})));
        assert!(holds(&job, &json!({"ActiveState": "activating"})));
        assert!(holds(
            &job,
            &json!({"ActiveState": "inactive", "Result": "success"})
        ));
        assert!(!holds(
            &job,
            &json!({"ActiveState": "failed", "Result": "exit-code"})
        ));
        assert!(!holds(&job, &json!({})));

        let disk = Check::DiskBelow {
            host: "nas".into(),
            pct: 85.0,
        };
        let disks = |p: &[Value]| json!({"disks": p.iter().enumerate().map(|(i, u)| json!({"mount": format!("/m{i}"), "used_pct": u})).collect::<Vec<_>>()});
        assert!(holds(&disk, &disks(&[json!(40), json!(84)])));
        assert!(!holds(&disk, &disks(&[json!(40), json!(85)])));
        assert!(!holds(&disk, &disks(&[json!(91)])));
        assert!(!holds(&disk, &disks(&[json!(40), Value::Null])));
        assert!(!holds(&disk, &disks(&[])));
        assert!(!holds(&disk, &json!({})));
    }

    #[tokio::test]
    async fn a_fix_that_cannot_be_checked_fails_closed() {
        // the args were cut at 300 characters: no longer JSON, so no unit
        let mut cut = action("restart_unit", "nas", json!({}), true);
        cut.args = format!("{{\"host\":\"nas\",\"unit\":\"{}", "x".repeat(290));
        let mut no_host = action("vacuum_journal", "nas", json!({"host": "nas"}), true);
        no_host.host = None;
        let found = checks(&[cut.clone(), no_host], &[], &cfg());
        assert_eq!(
            found,
            vec![
                Check::Unknown {
                    tool: "restart_unit".into()
                },
                Check::Unknown {
                    tool: "vacuum_journal".into()
                },
            ]
        );
        assert!(!holds(&found[0], &json!({"ActiveState": "active"})));
        let t = reads(vec![]);
        let r = verify(&t, &found).await;
        assert_eq!(
            r,
            Err("restart_unit did not hold: could not tell what the fix changed".into())
        );
        assert!(t.seen.lock().unwrap().is_empty(), "nothing to read");
        let c = settle(concl(Outcome::Fixed), &[fix_ok()], Some(r));
        assert_eq!(c.outcome, Outcome::NeedsYou);
        assert_eq!(
            c.diagnosis,
            "the fix did not hold: restart_unit did not hold: could not tell what the fix changed"
        );
        // only the failed fix: still nothing to check
        let mut failed = cut;
        failed.ok = false;
        assert!(checks(&[failed], &[], &cfg()).is_empty());
    }

    fn concl(outcome: Outcome) -> Conclusion {
        Conclusion {
            outcome,
            diagnosis: "restarted nginx".into(),
            recommendation: None,
        }
    }

    fn fix_ok() -> Action {
        action(
            "restart_unit",
            "nas",
            json!({"host": "nas", "unit": "nginx"}),
            true,
        )
    }

    #[test]
    fn settle_cases() {
        let ok = [fix_ok()];
        let fixed = concl(Outcome::Fixed);
        assert_eq!(settle(fixed.clone(), &ok, Some(Ok(()))), fixed);
        let c = settle(fixed.clone(), &[], None);
        assert_eq!(c.outcome, Outcome::NeedsYou);
        assert_eq!(c.diagnosis, NO_FIX);
        let c = settle(fixed.clone(), &ok, Some(Err("x did not hold: y".into())));
        assert_eq!(c.outcome, Outcome::NeedsYou);
        assert_eq!(c.diagnosis, "the fix did not hold: x did not hold: y");
        // fixed is only ever said after checks that held
        assert_eq!(settle(fixed, &ok, None).outcome, Outcome::NeedsYou);
        // a fix made, then a suggestion: a check that failed still needs the owner
        let rec = concl(Outcome::Recommend);
        assert_eq!(settle(rec.clone(), &ok, Some(Ok(()))), rec);
        assert_eq!(settle(rec.clone(), &[], None), rec);
        assert_eq!(
            settle(rec, &ok, Some(Err("e".into()))).outcome,
            Outcome::NeedsYou
        );
    }

    #[test]
    fn a_fix_that_held_is_not_hidden_as_no_action() {
        let ok = [fix_ok()];
        let none = concl(Outcome::NoAction);
        let c = settle(none.clone(), &ok, Some(Ok(())));
        assert_eq!(c.outcome, Outcome::Fixed);
        assert_eq!(c.diagnosis, "restarted nginx");
        let c = settle(none.clone(), &ok, Some(Err("x did not hold: y".into())));
        assert_eq!(c.outcome, Outcome::NeedsYou);
        // no fix: no_action stays
        assert_eq!(settle(none.clone(), &[], None), none);
        let mut failed = fix_ok();
        failed.ok = false;
        assert_eq!(settle(none.clone(), &[failed], None), none);
    }

    #[test]
    fn the_repeat_guard_needs_the_owner() {
        let mut refused = fix_ok();
        refused.ok = false;
        refused.result = repeat_refusal();
        for outcome in [
            Outcome::NoAction,
            Outcome::Recommend,
            Outcome::Fixed,
            Outcome::NeedsYou,
        ] {
            let c = settle(concl(outcome), std::slice::from_ref(&refused), None);
            assert_eq!(c.outcome, Outcome::NeedsYou, "{outcome:?}");
            assert_eq!(
                c.diagnosis,
                "restart_unit nginx.service on nas: already fixed 3 times in 24 h; this needs the owner"
            );
        }
        // other refusals do not
        let mut off = refused.clone();
        off.result = "refused: fixes are turned off".into();
        let rec = concl(Outcome::Recommend);
        assert_eq!(settle(rec.clone(), &[off], None), rec);
    }

    #[test]
    fn checks_from_triggers() {
        let mut cfg = cfg();
        cfg.checkins = toml::from_str::<Config>(
            "[[checkin]]\nname = \"backup\"\nevery_hours = 24\nhost = \"nas\"\nunit = \"backup\"\n",
        )
        .unwrap()
        .checkins;
        let triggers: Vec<String> = [
            "error on nas from php-fpm.service: child exited on signal 11",
            "nas is warn: tcp 22 failing (refused), disk /var at 91%, memory at 95%",
            "critical on nas from kernel: Out of memory",
            "error on nas from nginx.service: upstream timed out",
            "error on nas from backup.service: Failed with result 'exit-code'",
            "error on nas from checkin:backup: missed its check-in",
            "error on nas from sshd: error: kex_exchange_identification",
            "nas is down: unreachable: no answer",
            "…and 3 more",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let restart = action(
            "restart_unit",
            "nas",
            json!({"host": "nas", "unit": "nginx"}),
            true,
        );
        let trig = |c: Check| Check::Trigger(Box::new(c));
        assert_eq!(
            checks(std::slice::from_ref(&restart), &triggers, &cfg),
            vec![
                Check::UnitActive {
                    host: "nas".into(),
                    unit: "nginx.service".into()
                },
                trig(Check::UnitActive {
                    host: "nas".into(),
                    unit: "php-fpm.service".into()
                }),
                trig(Check::DiskBelow {
                    host: "nas".into(),
                    pct: 85.0
                }),
                // nginx.service is already checked; a check-in's job only has to have run
                trig(Check::JobRan {
                    host: "nas".into(),
                    unit: "backup.service".into()
                }),
            ]
        );
        // no fix succeeded: nothing is checked, triggers or not
        let mut failed = restart;
        failed.ok = false;
        assert!(checks(&[failed], &triggers, &cfg).is_empty());
        // a trigger check that did not hold says what it was
        let c = trig(Check::UnitActive {
            host: "nas".into(),
            unit: "php-fpm.service".into(),
        });
        assert!(!holds(&c, &json!({"ActiveState": "failed"})));
        assert!(holds(&c, &json!({"ActiveState": "active"})));
        assert_eq!(
            c.what(),
            "php-fpm.service on nas, which triggered the incident,"
        );
    }

    /// Answers each read with the next scripted outcome.
    struct Reads {
        answers: Mutex<Vec<(bool, Value)>>,
        seen: Mutex<Vec<(String, Value)>>,
    }

    impl Toolbox for Reads {
        async fn call(&self, name: &str, arguments: &str) -> ToolOutcome {
            self.seen
                .lock()
                .unwrap()
                .push((name.into(), serde_json::from_str(arguments).unwrap()));
            let (ok, v) = self.answers.lock().unwrap().remove(0);
            ToolOutcome {
                host: Some("nas".into()),
                ok,
                text: v.as_str().map_or_else(|| v.to_string(), String::from),
            }
        }
    }

    fn reads(answers: Vec<(bool, Value)>) -> Reads {
        Reads {
            answers: Mutex::new(answers),
            seen: Mutex::new(Vec::new()),
        }
    }

    #[tokio::test]
    async fn verify_reads_each_check_and_stops_at_the_first_failure() {
        let all = vec![
            Check::UnitActive {
                host: "nas".into(),
                unit: "nginx.service".into(),
            },
            Check::DiskBelow {
                host: "nas".into(),
                pct: 85.0,
            },
            Check::JobRan {
                host: "nas".into(),
                unit: "backup.service".into(),
            },
        ];
        let t = reads(vec![
            (true, json!({"ActiveState": "active"})),
            (true, json!({"disks": [{"mount": "/", "used_pct": 50}]})),
            (
                true,
                json!({"ActiveState": "inactive", "Result": "success"}),
            ),
        ]);
        assert_eq!(verify(&t, &all).await, Ok(()));
        let seen = t.seen.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![
                (
                    "unit_status".to_string(),
                    json!({"host": "nas", "unit": "nginx.service"})
                ),
                ("overview".to_string(), json!({"host": "nas"})),
                (
                    "unit_status".to_string(),
                    json!({"host": "nas", "unit": "backup.service"})
                ),
            ]
        );

        let t = reads(vec![
            (true, json!({"ActiveState": "active"})),
            (true, json!({"disks": [{"mount": "/var", "used_pct": 93}]})),
        ]);
        assert_eq!(
            verify(&t, &all).await,
            Err("disk cleanup on nas did not hold: /var at 93% (limit 85%)".into())
        );
        assert_eq!(t.seen.lock().unwrap().len(), 2, "stops at the first");

        let t = reads(vec![(true, json!({"ActiveState": "failed"}))]);
        assert_eq!(
            verify(&t, &all).await,
            Err("restart of nginx.service on nas did not hold: ActiveState is failed".into())
        );

        let t = reads(vec![(false, json!("could not reach nas: timed out"))]);
        assert_eq!(
            verify(&t, &all).await,
            Err(
                "restart of nginx.service on nas did not hold: could not reach nas: timed out"
                    .into()
            )
        );

        assert_eq!(verify(&reads(vec![]), &[]).await, Ok(()));
    }
}
