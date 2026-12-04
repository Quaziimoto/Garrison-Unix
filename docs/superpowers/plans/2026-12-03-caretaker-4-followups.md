<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# Caretaker part 4: follow-ups

Collected at the end of part 4 (safe fixes, checking after a fix, the repeat guard, the
evaluation set). Plan: `docs/superpowers/plans/2026-12-03-caretaker-4-fixes.md`.

## Owner checks after merge

- On a real outpost machine: re-run `install.sh --outpost KEY` and check that
  `ls -ld /var/lib/garrix-outpost /var/lib/garrix-outpost/.ssh` shows `root root`, and that
  the Pi can still call `overview`
  (`sudo -u garrix garrix -c /etc/garrix/garrix.toml outpost-call <host> overview`).
- On the Pi with the model (now unblocked: `install.sh --caretaker` sets it up; see part 5
  follow-ups): run `garrix eval` (see README, "Caretaker fixes"; a full run can
  take up to about 120 minutes). Turn `[caretaker] fixes = true` on only when it passes, plus
  a week of suggestions on the wall that look right.

## Owner to decide

- The eval may be too strict for a 2B model. Scenarios 13, 15 and 18
  (`load-spike-recovered`, `transient-network-error-resolved`, `unit-already-recovered`)
  accept only `no_action`, and scenarios 3, 4 and 8 (`disk-full-journal`,
  `disk-full-package-cache`, `missed-backup-rerun`) accept only `fixed`; so does scenario 1
  (`failed-unit-oom`). A sensible `recommend` there fails the run. Decide after the first Pi
  run whether to widen their `expect.outcomes`
  (`crates/garrix-core/tests/caretaker_eval/*.json`).

## Later (from the part 4 reviews; none blocks the merge)

Fixes and checks:
- A fix cut off after it was sent (caretaker turned off mid-fix) is stored `ok = 0`, so the
  repeat guard does not count it. Also count `SENT_THEN_CANCELLED` rows in `fix_count`.
- Chat: check `events.is_closed()` just before sending a fix, so a fix is not sent after the
  client has left (`caretaker/agent.rs`).
- `JobRan` accepts `Result=success`, which systemd also reports for a unit that never ran.
  Compare `ExecMainExitTimestamp` with the time of the fix.
- The disk check after a cleanup fails when any disk, even an unrelated one, is at or over
  `disk_warn_pct`. It fails safe; the README says so.
- The trigger check splits a disk reason on `", "`. A mount path with `, ` in it is misread.
- An error-level oneshot `.service` that is not a check-in job always fails the trigger check
  after a fix, so it ends `needs_you`. This fails safe.
- The incident prompt keeps the fixes-on rules if fixes are turned off mid-investigation.
  The schemas, conclusions and toolbox do follow the switch.
- When Garrix restarts, a fix that was in flight is shown as `failed`, not "may have run".
- Refused fixes also get a `Changed:` line in recaps; consider `Tried:` for those.

Model and queue:
- While the model is offline, down-host incidents wait too. They need no model; close them
  at once.
- A turn cut at the 110 s cap ends "ran out of time" even with budget left. Revisit after the
  Pi eval.
- No test for queue overflow while the model is offline, and none for the runner's
  out-of-time path after a fix.

Eval:
- The answer-key check doesn't validate the unit or mount part of a key.
- Unreachable-host scenarios answer unrecorded calls with `error: no recorded answer` or
  `{"ok": true}`; add a per-scenario default answer.
- `ScenarioToolbox` doesn't reuse `HubToolbox`'s check-in rule for `start_job`.
- Two eval tests assert only `!pass`, not which rule failed. No-conclusion is detected by
  diagnosis text; a flag on `Conclusion` would be sturdier.

Small:
- Plain `garrix recap` still prints the raw `Suggested:` line (only `recap ID` labels it).
- `main.rs` calls `geteuid` itself; `policy::running_as_root` already does. `libc = "0.2"`.
- Settings test for the fixes checkbox is a regex over the source.
- No hub test that a closed `fixed` incident shows among the recent rows.
- README: a few long lines need reflowing; the sentence about when an incident becomes
  "needs you" in "Caretaker fixes" would read better as a list.
- `DemoCaller` marks any restarted unit active, not only the failed one.
