# Garrix Rename Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Rename walldeck to Garrison-Unix ("Garrix") everywhere: crates, binary, config and data paths, environment variables, systemd units, system users, installer, packaging, web pages and docs. No migration code, because walldeck has never been installed anywhere and has no releases.

**Architecture:** A mechanical rename in four reviewable slices: Rust code, web pages, deployment and packaging, then docs and a final sweep. Every slice leaves the build and all tests green. Behavior does not change, only names.

**Tech Stack:** Rust workspace (cargo), plain JS with `node --test`, POSIX sh installer, systemd units, GitHub Actions.

**Spec:** Owner decisions recorded 2026-12-02 and 2026-12-03: the new name is Garrison-Unix, short name Garrix; a full rename; old `walldeck` names stop working; no migration (nothing is installed). The GitHub repo is already `Quaziimoto/Garrison-Unix`.

## Global Constraints

The name map. Every task applies it; nothing outside it is renamed.

| Old | New |
|---|---|
| crate `walldeck` (dir `crates/walldeck`), binary `walldeck` | `garrix` (dir `crates/garrix`), binary `garrix` |
| crate `walldeck-core` (dir `crates/walldeck-core`), `walldeck_core::` | `garrix-core` (dir `crates/garrix-core`), `garrix_core::` |
| `WALLDECK_TOKEN`, `WALLDECK_URL`, `WALLDECK_CONFIG`, `WALLDECK_OUTPOST_POLICY`, `WALLDECK_OUTPOST_LEDGER`, `WALLDECK_RELEASE_URL` | `GARRIX_TOKEN`, `GARRIX_URL`, `GARRIX_CONFIG`, `GARRIX_OUTPOST_POLICY`, `GARRIX_OUTPOST_LEDGER`, `GARRIX_RELEASE_URL` |
| `/etc/walldeck/walldeck.toml`, `/etc/walldeck/env`, `~/.config/walldeck/walldeck.toml` | `/etc/garrix/garrix.toml`, `/etc/garrix/env`, `~/.config/garrix/garrix.toml` |
| `/var/lib/walldeck` (and `caretaker_key` in it), `StateDirectory=walldeck` | `/var/lib/garrix`, `StateDirectory=garrix` |
| `/etc/walldeck-outpost/outpost.toml`, `/etc/sudoers.d/walldeck-outpost` | `/etc/garrix-outpost/outpost.toml`, `/etc/sudoers.d/garrix-outpost` |
| system users `walldeck`, `walldeck-outpost` | `garrix`, `garrix-outpost` (the `kiosk` user is unchanged) |
| `walldeck.service`, `walldeck-model.service`, `walldeck-kiosk.service`; `deploy/walldeck-run`; `/usr/local/bin/walldeck-kiosk` | `garrix.service`, `garrix-model.service`, `garrix-kiosk.service`; `deploy/garrix-run`; `/usr/local/bin/garrix-kiosk` |
| `/usr/local/bin/walldeck`, `/usr/local/share/walldeck`, `/usr/local/share/walldeck-model/model.gguf` | `/usr/local/bin/garrix`, `/usr/local/share/garrix`, `/usr/local/share/garrix-model/model.gguf` |
| `walldeck.example.toml`, `walldeck.dev.toml`, `walldeck-dev-errors.db` | `garrix.example.toml`, `garrix.dev.toml`, `garrix-dev-errors.db` |
| user agent `walldeck/{version}`; localStorage key `walldeck-token`; temp-dir prefixes `walldeck-*` | `garrix/{version}`; `garrix-token`; `garrix-*` |
| release asset `walldeck-<arch>-linux.tar.gz` (top dir `walldeck/`), release title `walldeck vX` | `garrix-<arch>-linux.tar.gz` (top dir `garrix/`), `Garrix vX` |
| repo URLs `Quaziimoto/walldeck` | `Quaziimoto/Garrison-Unix` |
| the name in prose, page titles, CLI help, log lines and the model's prompts (`walldeck`, `Walldeck`) | `Garrix` (commands, paths and code stay lowercase `garrix`) |
| README title `# walldeck` | `# Garrison-Unix (Garrix)` |

Unchanged on purpose: the `WD` JS namespace, the `/tv/` and `/api/` routes, the config file's sections and keys, the error database's schema and file name inside the state dir, the word "wall" for the TV page.

History is not rewritten: `docs/plans/` and `docs/superpowers/` plans and specs dated before 2026-12-03 keep the old name (see Task 4 for the note added to them).

## Review Focus

1. **A stray old name that only fails at runtime**, such as a path in a systemd unit, an env var in install.sh, or a sudoers line. A person installing on the Pi expects the first install to work. Task 3 pins this by staging an install with `--root` and grepping the staged tree for `walldeck`.
2. **The outpost's forced SSH command** must say `garrix outpost`, and the binary's `outpost` subcommand must still read `/etc/garrix-outpost/outpost.toml`. Covered by `crates/garrix/tests/outpost_cli.rs` (Task 1) and the staged `authorized_keys` line checked in Task 3.
3. **The env var rename is total.** A leftover `WALLDECK_TOKEN` read in the server would silently accept writes only from the local machine. Task 1's sweep greps `crates/` for `WALLDECK_`.
4. **Cargo.lock and CI** must match the new crate names, or `--locked` builds and the release job fail. Task 1 regenerates the lock entries; Task 3 checks the workflow paths.
5. **Git sees renames, not delete-plus-add**, so `git log --follow` keeps history. Use `git mv` for every moved file.

---

### Task 1: Rust crates and code

**Files:**
- Move: `crates/walldeck` → `crates/garrix`, `crates/walldeck-core` → `crates/garrix-core`, `walldeck.example.toml` → `garrix.example.toml`, `walldeck.dev.toml` → `garrix.dev.toml` (`git mv`; the code `include_str!`s the example config)
- Modify: `Cargo.toml` (members, `repository`), both crate `Cargo.toml`s, `Cargo.lock`, the two moved config files, `.gitignore` (`/garrix-dev-errors.db*`; keep `/DIR`), every `.rs` file that mentions the name (`git grep -il walldeck -- crates`)
- Test: the existing suites under `crates/garrix/tests/` and the unit tests; `config.rs`'s default-path test (around old line 1236) now expects `/h/.config/garrix/garrix.toml`

**Interfaces:**
- Produces: binary `garrix` (tests use `env!("CARGO_BIN_EXE_garrix")`), library crate `garrix_core`, the env var names and default paths from the name map. Tasks 2–4 rely on these exact names.

- [ ] **Step 1:** Update the tests that pin names first: the default config path test in `config.rs`, the `CARGO_BIN_EXE_walldeck` uses, and the `WALLDECK_*` env vars set in `crates/walldeck/tests/*.rs`. Run `cargo test --locked`: expect compile or test failures that name the new names.
- [ ] **Step 2:** `git mv` both crate directories; rename the packages and the dependency (`garrix-core = { version = "0.1.0", path = "../garrix-core" }`); `walldeck_core::` → `garrix_core::`; apply the name map to env vars, default paths (`OUTPOST_POLICY`, `OUTPOST_LEDGER`, config lookup), user agents, temp-dir prefixes, CLI help, log lines, and the model-facing text in `caretaker/prompt.rs` and `caretaker/toolbox.rs` ("Garrix noticed a problem…", "Garrix's view of every machine…"). Run `cargo build` once so `Cargo.lock` updates, then use `--locked` from here on.
- [ ] **Step 3:** Run `cargo test --locked`, `cargo clippy --locked --all-targets -- -D warnings` and `cargo fmt --check`. All pass. `git grep -in walldeck -- crates garrix.example.toml garrix.dev.toml ':!crates/garrix/web'` prints nothing.
- [ ] **Step 4:** Commit: `rename: crates, binary, env vars and paths are garrix`.

### Task 2: Web pages

**Files:**
- Modify: `crates/garrix/web/{index.html,admin.html,settings.html,app.js,settings.js,chat.js,logic.js,settings-model.js,style.css}` and the `*.test.js` that mention the name

**Interfaces:**
- Consumes: `GARRIX_TOKEN` (Task 1) in placeholder text.

- [ ] **Step 1:** Update the tests that pin text, for example any `walldeck` in `logic.test.js`, `settings-model.test.js` and `chat-model.test.js`. Run `node --test crates/garrix/web/*.test.js`: the changed assertions fail.
- [ ] **Step 2:** Apply the name map. Page titles are `Garrix`, `Garrix errors` and `Garrix settings`. Messages read "Connecting to Garrix…", "No data from Garrix", "check the garrix service", "Can't reach Garrix". The localStorage key is `garrix-token`, and token placeholders say `GARRIX_TOKEN`.
- [ ] **Step 3:** Node tests pass. `git grep -in walldeck -- crates/garrix/web` prints nothing. Start `cargo run -p garrix -- serve --demo --web-dir crates/garrix/web --listen 127.0.0.1:18080` and check that `curl -s 127.0.0.1:18080/tv/ | grep -o '<title>.*</title>'` prints `<title>Garrix</title>`. Stop the server.
- [ ] **Step 4:** Commit: `rename: the web pages say Garrix`.

### Task 3: Deployment, installer, packaging and CI

**Files:**
- Move: `deploy/walldeck.service`, `deploy/walldeck-model.service`, `deploy/walldeck-kiosk.service`, `deploy/walldeck-run` → `garrix*` (`git mv`)
- Modify: the moved files, `deploy/{kiosk.sh,pi-journal-remote.sh,send-errors.sh}`, `install.sh`, `scripts/package.sh`, `.github/workflows/{ci.yml,release.yml}`

**Interfaces:**
- Consumes: binary `garrix`, `garrix outpost`, env vars and paths (Task 1).

- [ ] **Step 1:** Apply the name map to all of the above. In `install.sh` that means `REPO="Quaziimoto/Garrison-Unix"`, the header comments and `--help` text, the user and group names, every path, the outpost `authorized_keys` forced command (`garrix outpost`), the sudoers file name, and `GARRIX_RELEASE_URL`.
- [ ] **Step 2:** Syntax-check: `for f in install.sh scripts/*.sh deploy/*.sh deploy/garrix-run; do sh -n "$f"; done` prints nothing.
- [ ] **Step 3:** Staged install. Run `sh install.sh --from-source --root "$S"` with `S` a fresh empty scratch directory (not `DIR/`). Expect:
  - `$S/usr/local/bin/garrix`, `$S/etc/garrix/garrix.toml`, `$S/etc/garrix/env` containing `GARRIX_TOKEN=` and `$S/etc/systemd/system/garrix.service` exist.
  - `grep -rIl walldeck "$S"` prints nothing. The binary is excluded by `-I`; also run `strings "$S/usr/local/bin/garrix" | grep -ci walldeck`, which should print `0`.
  - Then delete `$S`. The staged env holds a fresh token, so never commit it.
- [ ] **Step 4:** Outpost line. Read the `--outpost` code path and check that the `authorized_keys` line it writes is `command="/usr/local/bin/garrix outpost",…`. If `outpost_cli.rs` or a shell test covers it, run that; otherwise quote the line in the report.
- [ ] **Step 5:** `scripts/package.sh` produces `dist/garrix-<arch>-linux.tar.gz` whose top directory is `garrix/`. Check with `tar -tzf … | head`, then delete `dist/`'s new files. Full `cargo test --locked` and node tests still pass.
- [ ] **Step 6:** Commit: `rename: services, users, installer and releases are garrix`.

### Task 4: README, docs and the final sweep

**Files:**
- Modify: `README.md`, `docs/superpowers/specs/2026-12-02-caretaker-design.md`, `docs/superpowers/plans/2026-12-02-caretaker-{1,2,3}-followups.md`; `docs/screenshot.png` stays

- [ ] **Step 1:** README: title `# Garrison-Unix (Garrix)`. Apply the name map to every command, path, env var, unit, user and URL. Prose uses "Garrix". The install line is `curl -fsSL https://raw.githubusercontent.com/Quaziimoto/Garrison-Unix/main/install.sh | sudo sh -s -- …`.
- [ ] **Step 2:** Add one line under the title of the design spec and of each follow-ups file. Leave older plans untouched; they are history. The line: `> Renamed 2026-12-03: walldeck is now Garrix. Read walldeck names here by the name map in docs/superpowers/plans/2026-12-03-garrix-rename.md.`
- [ ] **Step 3:** Sweep: `git grep -il walldeck -- ':!docs/plans' ':!docs/superpowers'` prints only `docs/superpowers/plans/2026-12-03-garrix-rename.md` (this plan). Run the full set: `cargo test --locked`, clippy, fmt, node tests.
- [ ] **Step 4:** Commit: `rename: README and docs say Garrix`.

## After the merge (owner)

- Optional: move the checkout from `~/walldeck` to `~/garrix` (`mv ~/walldeck ~/garrix`), then `cargo clean` there, since `target/` caches absolute paths.
