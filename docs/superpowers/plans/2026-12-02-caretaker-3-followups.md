# Caretaker part 3: follow-ups

> Renamed 2026-12-03: walldeck is now Garrix. Read walldeck names here by the name map in docs/superpowers/plans/2026-12-03-garrix-rename.md.

Collected from the final review of part 3 (incidents and recaps, recommend-only). Fixed before the
merge: one item per host during a storm or while a host flaps (15-minute quiet time after an
incident closes), the wall's full waiting count, the hourly refresh of the 24 h counts, and the
README's `daily_recap` sentence. Nothing here blocks part 3.

## Owner to confirm

- The 15-minute quiet time also means a host that goes `down` within 15 minutes of a
  "nothing to do" incident gets no new incident; the trigger is added to the old one. The host
  panel still shows it down. Shorten `QUIET_SECS` (`caretaker/queue.rs`) if that is too quiet.

## Done in part 4

All of these were done in part 4 (`docs/superpowers/plans/2026-12-03-caretaker-4-fixes.md`,
Task 5 unless noted).

- ~~When the time limit runs out, the investigation ends as "needs you" with no last turn to
  conclude. Running out of steps gets one conclude-only turn; time should too (the spec says
  "then it must conclude").~~ One conclude-only turn when time runs out.
- ~~A background model turn longer than `MODEL_WAIT` (60 s) makes a chat question get 503. Cap a
  background turn's timeout below `MODEL_WAIT`.~~ `MODEL_WAIT` is 120 s and a background turn
  is capped at 110 s; a waiting chat question gets the model before the next step.
- ~~While the model is offline (`model_ok == Some(false)`), every trigger becomes "needs you: the
  model failed". Skip or batch investigations while it is offline.~~ Incidents wait in the
  queue while the model is offline, down hosts too; the README says so (Task 7).
- ~~An error group that rises from warning to error never triggers (`triggers.rs` only watches
  `acked_at`). Remember the level too.~~ A warning→error rise triggers.
- ~~`walldeck recap ID` labels every failed call "refused" (`client.rs`), including unreachable
  hosts and cancelled calls. Say `failed` for those.~~ `failed` for everything but a refusal.
- ~~Turning the caretaker off mid-investigation builds the recap before the aborted task writes
  its "cancelled" action, so that call is missing from the recap.~~ The recap shows cancelled
  calls.
- ~~Error and log text from the machines reaches the model and can steer its suggestion. Say in
  the README and the CLI that suggestions are the model's, to check before running.~~ README
  paragraph; `garrix recap ID` labels it `suggestion (from the model; check before running)`.

Owner checks for part 4 are in `docs/superpowers/plans/2026-12-03-caretaker-4-followups.md`.
