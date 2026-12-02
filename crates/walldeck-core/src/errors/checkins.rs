// SPDX-License-Identifier: GPL-3.0-or-later
//! Jobs that must check in on time (a nightly backup): late means an error on the wall.
use super::{ErrorEvent, Level};
use crate::config::Checkin;

pub fn every_secs(job: &Checkin) -> u64 {
    (job.every_hours * 3600.0).round().max(60.0) as u64
}

/// When the next check-in is due at the latest. A job that never checked in is timed
/// from when walldeck started, so a fresh install doesn't cry wolf.
pub fn deadline(job: &Checkin, last: Option<u64>, started: u64) -> u64 {
    last.unwrap_or(started) + every_secs(job) + job.grace_minutes * 60
}

/// Raise "missed" now? Once when the deadline passes, then once per further period.
pub fn should_raise(
    job: &Checkin,
    last: Option<u64>,
    started: u64,
    last_raised: Option<u64>,
    now: u64,
) -> bool {
    let due = deadline(job, last, started);
    now > due && last_raised.is_none_or(|r| r < due || now >= r + every_secs(job))
}

pub fn source(job: &Checkin) -> String {
    format!("checkin:{}", job.name)
}

fn host(job: &Checkin) -> String {
    job.host.clone().unwrap_or_else(|| "walldeck".into())
}

fn hours(h: f64) -> String {
    if h >= 24.0 && (h / 24.0).fract() == 0.0 {
        let d = h / 24.0;
        if d == 1.0 {
            "day".into()
        } else {
            format!("{d} days")
        }
    } else if h == 1.0 {
        "hour".into()
    } else {
        format!("{h} hours")
    }
}

pub fn missed(job: &Checkin, now: u64) -> ErrorEvent {
    ErrorEvent {
        host: host(job),
        source: source(job),
        level: Level::Error,
        message: format!(
            "{} missed its check-in (expected every {})",
            job.name,
            hours(job.every_hours)
        ),
        at: now,
    }
}

pub fn failed(job: &Checkin, message: Option<&str>, now: u64) -> ErrorEvent {
    ErrorEvent {
        host: host(job),
        source: source(job),
        level: Level::Error,
        message: match message.map(str::trim).filter(|m| !m.is_empty()) {
            Some(m) => format!("{} failed: {m}", job.name),
            None => format!("{} reported a failure", job.name),
        },
        at: now,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job() -> Checkin {
        Checkin {
            name: "backup".into(),
            every_hours: 24.0,
            grace_minutes: 60,
            host: Some("nas".into()),
            unit: None,
        }
    }

    const H: u64 = 3600;

    #[test]
    fn deadline_from_last_or_start() {
        assert_eq!(deadline(&job(), Some(1000), 0), 1000 + 25 * H);
        assert_eq!(deadline(&job(), None, 500), 500 + 25 * H);
    }

    #[test]
    fn raises_once_per_missed_period() {
        let j = job();
        let due = 25 * H;
        assert!(!should_raise(&j, Some(0), 0, None, due));
        assert!(should_raise(&j, Some(0), 0, None, due + 1));
        assert!(!should_raise(&j, Some(0), 0, Some(due + 1), due + 61));
        assert!(should_raise(
            &j,
            Some(0),
            0,
            Some(due + 1),
            due + 1 + 24 * H
        ));
        // checked in again after that: the old raise no longer blocks a new deadline
        let last = due + 10;
        assert!(!should_raise(
            &j,
            Some(last),
            0,
            Some(due + 1),
            last + 2 * H
        ));
        assert!(should_raise(
            &j,
            Some(last),
            0,
            Some(due + 1),
            last + 25 * H + 1
        ));
    }

    #[test]
    fn messages() {
        assert_eq!(
            missed(&job(), 5).message,
            "backup missed its check-in (expected every day)"
        );
        assert_eq!(missed(&job(), 5).host, "nas");
        assert_eq!(missed(&job(), 5).source, "checkin:backup");
        let six = Checkin {
            every_hours: 6.0,
            host: None,
            ..job()
        };
        assert_eq!(
            missed(&six, 5).message,
            "backup missed its check-in (expected every 6 hours)"
        );
        assert_eq!(missed(&six, 5).host, "walldeck");
        assert_eq!(
            failed(&job(), Some(" rsync exit 23 "), 1).message,
            "backup failed: rsync exit 23"
        );
        assert_eq!(failed(&job(), None, 1).message, "backup reported a failure");
    }
}
