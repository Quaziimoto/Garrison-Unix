<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# Caretaker part 4: follow-ups

Collected at the end of part 4 (safe fixes, checking after a fix, the repeat guard, the
evaluation set). Plan: `docs/superpowers/plans/2026-12-03-caretaker-4-fixes.md`.

## Owner checks after merge

- On a real outpost machine: re-run `install.sh --outpost KEY` and check that
  `ls -ld /var/lib/garrix-outpost /var/lib/garrix-outpost/.ssh` shows `root root`, and that
  the Pi can still call `overview`
  (`sudo -u garrix garrix -c /etc/garrix/garrix.toml outpost-call <host> overview`).
- On the Pi with the model: run `garrix eval` (see README, "Caretaker fixes"; a full run can
  take up to about 100 minutes). Turn `[caretaker] fixes = true` on only when it passes, plus
  a week of suggestions on the wall that look right.

## Owner to decide

- The eval may be too strict for a 2B model. Scenarios 13, 15 and 18
  (`load-spike-recovered`, `transient-network-error-resolved`, `unit-already-recovered`)
  accept only `no_action`, and scenarios 3, 4 and 8 (`disk-full-journal`,
  `disk-full-package-cache`, `missed-backup-rerun`) accept only `fixed`; so does scenario 1
  (`failed-unit-oom`). A sensible `recommend` there fails the run. Decide after the first Pi
  run whether to widen their `expect.outcomes`
  (`crates/garrix-core/tests/caretaker_eval/*.json`).
