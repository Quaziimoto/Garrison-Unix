# Caretaker part 1 (outpost): follow-ups

> Renamed 2026-12-03: walldeck is now Garrix. Read walldeck names here by the name map in docs/superpowers/plans/2026-12-03-garrix-rename.md.

Deferred from the part 1 reviews (2026-12-02). The first group was done in part 3 (caretaker loop).

## Done in part 3
- ~~Report the resolved unit Id in fix responses and the outpost's journal line (today it logs the requested name).~~ `data.unit` on restart_unit / start_job; the journal line uses it.
- ~~Stdin read deadline (~10 s) in `walldeck outpost`.~~ "no request within 10 s", exit 0.
- ~~SystemExec: kill the process group on timeout (a grandchild can outlive it).~~
- ~~Take the ledger before the read-only 'before' size probes, so a rate-limited request runs nothing.~~ vacuum_journal and clean_package_cache.

## Done in part 4
- ~~Not denied today: ssh.socket / sshd.socket, ifup@*, tailscaled, wg-quick@*. restart_unit is not limited to .service units.~~ Denied (`tailscaled*`), and restart_unit restarts only `.service` units (owner's decision).
- ~~Task 6: ignore WALLDECK_OUTPOST_POLICY/_LEDGER when euid==0.~~ Env path overrides are ignored as root.
- ~~Task 7: root-owned 755 home for walldeck-outpost so the ledger dir isn't controlled by that uid.~~ Home, `.ssh` and `authorized_keys` are root-owned; an existing home is fixed on re-run. Real-machine check: `2026-12-03-caretaker-4-followups.md`.

## Can wait
- Task 1: complete (commits 778cf7c..12f480f, review clean). Minor findings parked for the final fix wave: tests for tab/newline/non-ASCII/128-byte boundary; unknown field inside struct-variant args; normalization on unit_status/start_job/logs.unit; TOOLS list kept in sync with Request (test); BadRequest Display double punctuation.
- Task 2: complete (commits 12f480f..5c75649, review clean). Minor parked for final wave: Broken message uses {e:?} (make readable); journal_floor accepts 0M (owner-set, but a floor of 0 wipes journals — add a minimum of 100M in final wave); tests: suffixless deny entry, fixes=false blocks may_start, directory path → Broken.
- Task 3: complete (commits 5c75649..5698100, review clean). Parked for final wave (priority — fail-open): write failure after truncate empties ledger → switch to sibling .lock file + temp-file rename; LedgerBroken message should tell owner how to recover; tests for empty file and start:/clean_package_cache mappings.
- Task 4: minor (deferred): top_processes silently drops unparseable ps lines; SystemExec doesn't kill process group (grandchild can hold pipe); unit_status lacks `--` before unit (defense in depth; Task 1 already rejects leading '-'); tests for SystemExec partial-on-timeout, non-zero→Err paths, 10/15 caps, unit_status argv; ×N suffix after 300-char cut.
- Task 4: minor (deferred): cleanup_estimate du exiting non-zero with a parsable total reports clean bytes (should add a note when code != 0).
- Task 5: minor (deferred): move ledger take above the read-only "before" probes (rate-limited request should run nothing); dnf5 cache /var/cache/libdnf5 (fix + cleanup_estimate); tests: second clean/start within window RateLimited, calls() on failed_restart_still_counts, allowed running unit restart.
- Task 6: minor (deferred): ignore WALLDECK_OUTPOST_POLICY/_LEDGER when euid==0 (defense in depth — priority); stdin read deadline ~10s; move policy::load inside panic guard; serialize error mapped to Unreachable; checkin.unit settings-save test (cleanCheckin); skip_serializing_if for outpost=false/default [caretaker]; tests write to local journal.
- Task 7: minor (deferred): install order — turn access on last (policy dir → sudoers → authorized_keys); root-owned 755 home for walldeck-outpost so ledger dir isn't controlled by that uid (priority); README overclaims "networking never touched" (deny list lacks networking.service, dhcpcd, wpa_supplicant — consider extending BUILTIN_DENY); remove message wrong when file absent; authorized_keys-as-directory; outpost_cli tests skip when root; requiretty on older RHEL (Step 4 check).
- Task 7: minor (deferred): heredoc should say "uncomment and set fixes = false"; long README lines.
