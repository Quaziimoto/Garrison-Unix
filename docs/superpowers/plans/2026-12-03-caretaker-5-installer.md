# Caretaker part 5: `install.sh --caretaker`

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** One command on the Pi, `sudo sh install.sh --caretaker`, installs or upgrades Garrix and also sets up the caretaker. It installs a pinned, checksum-checked `llama-server` and the Qwen3.5-2B model and starts `garrix-model`. It makes the caretaker SSH key and turns the caretaker on, with fixes still off. Finally it prints the one line to run on each machine. `--uninstall` removes it all again.

**Architecture:** All of it lives in `install.sh` (POSIX sh), next to the existing `--kiosk` and `--outpost` code. The script decides nothing that Rust could decide better. Turning the caretaker on goes through a new `garrix caretaker-on` subcommand, which uses `Config::load` and `Config::save` (validated, with a `.bak`). The installer is tested end to end by a Rust integration test. That test runs `install.sh --caretaker --root DIR` against fake local downloads (`file://` URLs).

**Tech Stack:** POSIX sh, curl, sha256sum, tar, ssh-keygen, cmake (source build only); Rust (clap) for `caretaker-on`; `std::process::Command` integration tests.

**Spec:** `docs/superpowers/specs/2026-12-02-caretaker-design.md` §1 (model service) and §7 (install). The README sections "Caretaker model" and "Caretaker outposts" give today's steps by hand; the installer automates them.

## Global Constraints

- Owner decisions (2026-12-03):
  - **llama-server:** llama.cpp stable `v1.1.0` = build tag **`b12774`** (commit `171527522610996f5f0acf12334e185156ca8f44`).
    - Use the prebuilt release tarball when the machine's glibc is **≥ 2.38**.
    - Otherwise build that same tag from source.
    - Prebuilt assets, verified by sha256:
      - `llama-b12774-bin-ubuntu-arm64.tar.gz`: `068e15b27cfaf2733855c313baad26fbce84952cbb770500e806073c41aa4214`
      - `llama-b12774-bin-ubuntu-x64.tar.gz`: `ab5837cca2317cfb7ecb5f85b550934e7355cd9df74cdde6e106581457034dbb`
    - Both come from `https://github.com/ggml-org/llama.cpp/releases/download/b12774/`.
  - **Model:** `https://huggingface.co/unsloth/Qwen3.5-2B-GGUF/resolve/f6d5376be1edb4d416d56da11e5397a961aca8ae/Qwen3.5-2B-Q4_K_M.gguf`, sha256 `aaf42c8b7c3cab2bf3d69c355048d4a0ee9973d48f16c731c0520ee914699223`, 1280835840 bytes.
  - **Config:** `--caretaker` sets `[caretaker] enabled = true` and restarts Garrix. It never touches `fixes`.
- The prebuilt tarball's binaries find their shared libraries through RPATH `$ORIGIN`. They need `libgomp.so.1`, `libssl.so.3` and `libcrypto.so.3` from the system.
- Paths:
  - The whole llama.cpp directory goes to `/usr/local/lib/garrix-llama/`, with a `VERSION` file holding the tag.
  - The model goes to `/usr/local/share/garrix-model/model.gguf`, mode 644 (the unit uses `DynamicUser`).
  - The unit is `/etc/systemd/system/garrix-model.service`, and its `ExecStart` runs `/usr/local/lib/garrix-llama/llama-server`.
  - The key is `/var/lib/garrix/caretaker_key` (`Caretaker::outpost_key`'s default), owned by `garrix`, mode 600. The `.pub` is 644.
- Nothing downloaded is used before its sha256 matches. A download is written to `NAME.part` and moved into place only after it checks out.
- Overrides for mirrors and tests: `GARRIX_LLAMA_URL` (the directory holding the tarball) with `GARRIX_LLAMA_SHA256`, and `GARRIX_MODEL_URL` (the full file URL) with `GARRIX_MODEL_SHA256`. A checksum override is honoured **only** when its URL override is also set. `GARRIX_GLIBC_VERSION` overrides the detected glibc version (for tests).
- Re-runs:
  - Skip llama.cpp when `VERSION` already says `b12774`.
  - Skip the model download when the file's sha256 already matches.
  - Never replace an existing caretaker key, because the outposts trust it.
- `--root DIR` staging works as today: no apt, no systemctl, no users. The commands that would change the system print `(staging, skipped)`. ssh-keygen still runs, into `$ROOT`.
- `--caretaker` combines with the normal install flags (`--kiosk`, `--receive-journals`, `--version`, `--from-source`, `--root`). It conflicts with `--outpost`, `--outpost-remove` and `--uninstall`.
- Every new `.rs` file starts with `// SPDX-License-Identifier: GPL-3.0-or-later`.
- Done means all of these pass:
  - `cargo test --locked`
  - `cargo clippy --locked --all-targets -- -D warnings`
  - `cargo fmt --check`
  - `node --test crates/garrix/web/*.test.js`
  - `sh -n install.sh`
- Commit messages end with a blank line, then `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Never push, never run `sudo`, and never run `install.sh` other than with `--root`. The tests never reach the network: every download is a `file://` fake.

## Review Focus

1. **A model download cut off halfway, then the installer run again.** Expected: the partial file is never used as the model. The re-run downloads again, and the service starts only on a file whose checksum matched. Test `interrupted_model_download_is_not_used` (Task 3).
2. **Re-running `--caretaker` to upgrade Garrix.** Expected: the caretaker key is unchanged, so every outpost keeps working. A model that already matches is not downloaded again, and llama.cpp is not reinstalled. Test `rerun_keeps_key_and_skips_downloads` (Task 3).
3. **Not enough disk space for the 1.28 GB model.** Expected: a clear error naming how much is needed, before anything is downloaded. Garrix itself stays installed and running. Test `too_little_space_stops_before_download` (Task 3, with a `GARRIX_FREE_KB` override).
4. **A checksum that doesn't match**, from a bad mirror or a tampered file. Expected: refused, and nothing is installed from it. Test `llama_checksum_mismatch_installs_nothing` (Task 2) and `model_checksum_mismatch_installs_nothing` (Task 3).
5. **An older Raspberry Pi OS (glibc 2.36) or a 32-bit OS.** Expected:
   - With old glibc, it takes the source-build path and says so.
   - On 32-bit it stops with "the caretaker needs a 64-bit OS" before downloading anything.
   - Tests `old_glibc_builds_from_source` and `unsupported_arch_is_refused` (Task 2).

---

### Task 1: `garrix caretaker-on`

**Files:**
- Modify: `crates/garrix/src/main.rs` (`Cmd::CaretakerOn`, its handler)
- Test: `crates/garrix/tests/caretaker_api.rs` or a new `crates/garrix/tests/caretaker_on.rs` (CLI-level, using `CARGO_BIN_EXE_garrix`)

**Interfaces:**
- Produces: `garrix caretaker-on -c FILE`. It loads the config, sets `caretaker.enabled = true`, keeps every other field (`fixes` included), and saves with `Config::save`. That keeps a `.bak` and refuses an invalid config. On success it prints `caretaker on in FILE (fixes are off)`, or `… (fixes are on)` if they already were, and exits 0. A config that won't load exits non-zero with the load error. Running it twice leaves the same result.

- [ ] **Step 1: Write the failing tests:**
  - `caretaker_on_adds_the_section`: a starter config (`garrix init --starter -c F`) with no `[caretaker]`. Afterwards `Config::load(F).caretaker.enabled == true`, `fixes == false`, and `F.bak` exists.
  - `caretaker_on_keeps_other_settings`: a config with `[caretaker] fixes = true`, `max_minutes = 3`, `model_url = "http://127.0.0.1:9999"`. Afterwards `enabled` is true and the other three are unchanged.
  - `caretaker_on_twice_is_the_same`.
  - `caretaker_on_bad_config_fails`: a file that doesn't parse gives exit ≠ 0, and the file is unchanged.
- [ ] **Step 2: Run them; they fail.** `cargo test --locked -p garrix --test caretaker_on`
- [ ] **Step 3: Implement.** Help text: "Turn the caretaker on in the config (fixes stay as they are)."
- [ ] **Step 4: Run them; they pass.** Then run the Done checks.
- [ ] **Step 5: Commit**: `garrix caretaker-on: turn the caretaker on in the config`

### Task 2: Installer: llama-server

**Files:**
- Modify: `install.sh` (flag `--caretaker` in `parse_args` and the help header; the functions below), `deploy/garrix-model.service` (`ExecStart` path, header comment: installed by `install.sh --caretaker`)
- Create: `crates/garrix/tests/install_caretaker.rs` (the harness, plus this task's tests)

**Interfaces:**
- Produces, in `install.sh`:
  - `CARETAKER=0|1`.
  - `LLAMA_TAG=b12774`, `LLAMA_COMMIT=1715275…`, `LLAMA_DIR=/usr/local/lib/garrix-llama`, plus the two sha256 constants.
  - `llama_sha ASSET_ARCH` and `model_sha` print the checksum to check: the override only when its URL override is set, else the pinned value.
  - `arch()` reads `${GARRIX_ARCH:-$(uname -m)}`; the script ends `[ "${GARRIX_INSTALL_NO_MAIN:-}" = 1 ] || main "$@"` so tests can source it.
  - `glibc_version()` prints `2.41`-style, from `GARRIX_GLIBC_VERSION` or `getconf GNU_LIBC_VERSION`.
  - `glibc_ok()` succeeds when the version is ≥ 2.38.
  - `install_llama()`:
    - It is a no-op with `say "llama.cpp $LLAMA_TAG already installed"` when `$ROOT$LLAMA_DIR/VERSION` matches.
    - If `arch` is empty, it dies with `the caretaker needs a 64-bit OS (aarch64 or x86_64)`.
    - If glibc is ok, it calls `llama_prebuilt`. Otherwise it warns `glibc $v is older than 2.38: building llama.cpp $LLAMA_TAG from source (about 20-30 minutes on a Pi 5)` and calls `llama_source`.
  - `llama_prebuilt()`: downloads to `$WORK/NAME.part`, checks the sha256, extracts, and replaces `$ROOT$LLAMA_DIR` with the extracted `llama-$LLAMA_TAG/` contents. It then writes `VERSION`. It dies on a mismatch with `checksum mismatch for NAME; nothing installed`.
  - `llama_source()`:
    - First, through `sys`: `apt-get install -y build-essential cmake git libssl-dev`, when apt exists.
    - Then: `git clone --depth 1 --branch $LLAMA_TAG`, check that `git rev-parse HEAD` equals `LLAMA_COMMIT` (die otherwise), and run `cmake -B build -DCMAKE_BUILD_TYPE=Release -DLLAMA_BUILD_TESTS=OFF -DLLAMA_BUILD_EXAMPLES=OFF` and `cmake --build build --target llama-server -j $(nproc)`.
    - Copy `build/bin/*` into `$LLAMA_DIR` and write `VERSION`.
    - In staging, the clone and the build run through `sys` (printed, skipped). Nothing is written then, and that is fine.
  - Runtime libraries: through `sys`, `apt-get install -y libgomp1 libssl3` when apt exists. Without apt, `warn` and list `libgomp.so.1` and `libssl.so.3`. (`libssl3` may be `libssl3t64`: try both, as `setup_kiosk` does for chromium.)

- [ ] **Step 1: Write the harness and the failing tests.**
  - The harness is a helper that builds a temp tree:
    - A fake Garrix release: `garrix-$(arch)-linux.tar.gz` containing `garrix/garrix` (copied from `env!("CARGO_BIN_EXE_garrix")`), `garrix/deploy/` (copied from the repo), `garrix/garrix.example.toml`, and `SHA256SUMS`.
    - A fake llama tarball: `llama-b12774-bin-ubuntu-{arm64|x64}.tar.gz` containing `llama-b12774/llama-server` (a `#!/bin/sh` script that prints a version) and one `libfake.so`.
    - A fake model file of a few bytes.
  - It runs `sh install.sh --caretaker --root R` with `GARRIX_RELEASE_URL`, `GARRIX_LLAMA_URL` + `GARRIX_LLAMA_SHA256`, `GARRIX_MODEL_URL` + `GARRIX_MODEL_SHA256` (all `file://`) and `GARRIX_GLIBC_VERSION=2.41`.
  - Tests:
    - `prebuilt_llama_is_installed`: `R/usr/local/lib/garrix-llama/llama-server` and `libfake.so` exist; `VERSION` is `b12774`; `R/etc/systemd/system/garrix-model.service` has `ExecStart=/usr/local/lib/garrix-llama/llama-server`.
    - `llama_checksum_mismatch_installs_nothing`: the wrong `GARRIX_LLAMA_SHA256` gives exit ≠ 0, stderr contains `checksum mismatch`, and `R/usr/local/lib/garrix-llama` does not exist.
    - `checksum_override_needs_its_url`: source the script with `GARRIX_INSTALL_NO_MAIN=1` (`sh -c '. ./install.sh; llama_sha arm64'`); with only `GARRIX_LLAMA_SHA256=bad` set it prints the pinned `068e15b2…`, with `GARRIX_LLAMA_URL` also set it prints `bad`. Same for `model_sha`.
    - `old_glibc_builds_from_source`: `GARRIX_GLIBC_VERSION=2.36`, and stdout contains `building llama.cpp b12774 from source` and `(staging, skipped) git clone`.
    - `unsupported_arch_is_refused`: `GARRIX_ARCH=armv7l` (`arch()` reads `${GARRIX_ARCH:-$(uname -m)}`). Exit ≠ 0, the message from above, and nothing under `R/usr/local/lib/garrix-llama`.
    - `caretaker_conflicts_with_outpost_and_uninstall`.
- [ ] **Step 2: Run them; they fail.** `cargo test --locked -p garrix --test install_caretaker`
- [ ] **Step 3: Implement.** `main` runs `install_llama` after `start_service` and only with `--caretaker`. 
- [ ] **Step 4: Run them; they pass.** Also run `sh -n install.sh` and the Done checks.
- [ ] **Step 5: Commit**: `install.sh --caretaker: pinned llama-server, prebuilt or built from source`

### Task 3: Installer: model, key, config, start, uninstall

**Files:**
- Modify: `install.sh`, `crates/garrix/tests/install_caretaker.rs`

**Interfaces:**
- Consumes: `garrix caretaker-on -c FILE` (Task 1), the harness and `install_llama` (Task 2).
- Produces, in `install.sh`:
  - `MODEL_URL`, `MODEL_SHA256`, `MODEL_BYTES=1280835840` and `MODEL=/usr/local/share/garrix-model/model.gguf`.
  - `install_model()`:
    - If `$ROOT$MODEL` already has the right sha256, it says so and skips the download.
    - Otherwise it checks free space on the model's filesystem. That comes from `GARRIX_FREE_KB`, or `df -Pk`. It needs at least the model size plus 200 MB, or it dies with `the model needs about 1.5 GB free in /usr/local/share; only N MB free`.
    - It downloads with `curl -fL --retry 3` to `$ROOT$MODEL.part`, checks the sha256, then runs `mv`, `chmod 644`, and creates the directory with mode 755. On a mismatch it removes the `.part` file and dies.
  - `setup_caretaker_key()`:
    - If `$ROOT$STATE/caretaker_key` is missing, run `ssh-keygen -t ed25519 -N '' -C garrix-caretaker -f …`, then `sys chown garrix:garrix` and `chmod 600` the key and `644` the `.pub`.
    - An existing key is never touched.
  - `start_model()`:
    - `sys systemctl daemon-reload`, then `sys systemctl enable garrix-model`, then `sys systemctl restart garrix-model`.
    - When not staging, poll `curl -fs http://127.0.0.1:8081/health` every 5 s for up to 180 s.
    - On success, `say "the model is up"`. Otherwise warn `the model didn't answer within 3 minutes; Garrix keeps working without it. Check: journalctl -u garrix-model -n 50`. Don't fail the install.
  - The config step runs `"$ROOT$BIN" caretaker-on -c "$ROOT$ETC/garrix.toml"`, then restarts Garrix through the existing `start_service` path. Order it so Garrix restarts once.
  - Summary lines, with `--caretaker`:
    - `Caretaker: on (fixes off; see "Caretaker fixes" in the README)`.
    - `Ask it:    garrix ask "is anything wrong?"`.
    - `On each machine it may look after:` followed by `curl -fsSL https://raw.githubusercontent.com/$REPO/main/install.sh | sudo sh -s -- --outpost "<contents of caretaker_key.pub>"`. The key is quoted exactly as the outpost check accepts it.
    - `then set outpost = true on that [[host]]`.
  - `uninstall()` also:
    - runs `sys systemctl disable --now garrix-model`;
    - removes the unit, `$LLAMA_DIR` and `/usr/local/share/garrix-model`;
    - keeps the key unless `--purge` (`$STATE` goes then anyway).

- [ ] **Step 1: Write the failing tests** (in `install_caretaker.rs`):
  - `caretaker_install_end_to_end`:
    - the model is at `R/usr/local/share/garrix-model/model.gguf`, mode 644, with the fake content;
    - `R/var/lib/garrix/caretaker_key` and `.pub` exist, mode 600 and 644;
    - `Config::load(R/etc/garrix/garrix.toml)` has `caretaker.enabled && !caretaker.fixes`;
    - stdout contains `--outpost "ssh-ed25519 ` followed by the `.pub` contents, and `set outpost = true`.
  - `rerun_keeps_key_and_skips_downloads`: run twice. The second time, the fake model and llama URLs point at a missing path. The second run succeeds, the key bytes are unchanged, and stdout says `already installed` and that the model is already in place.
  - `interrupted_model_download_is_not_used`: pre-create `model.gguf.part` with junk and no `model.gguf`, and point `GARRIX_MODEL_URL` at a missing file. The run exits ≠ 0, and `model.gguf` doesn't exist. Then run with the good URL: it succeeds, and `model.gguf` has the right content.
  - `model_checksum_mismatch_installs_nothing`: no `model.gguf`, and no `.part` left behind.
  - `too_little_space_stops_before_download`: with `GARRIX_FREE_KB=100000`, the run exits ≠ 0 and the message names the space. `R/usr/local/bin/garrix` still exists, because Garrix itself was installed first.
  - `uninstall_removes_the_caretaker`: install, then `--uninstall --root R`. The unit, `garrix-llama` and `garrix-model` are gone, and `caretaker_key` is still there. Then `--uninstall --purge`: the key is gone.
- [ ] **Step 2: Run them; they fail.**
- [ ] **Step 3: Implement.** The `main` order with `--caretaker` is:
  1. `get_files`
  2. `install_files`
  3. `setup_user`
  4. `setup_config`
  5. journals
  6. `install_llama`
  7. `install_model`
  8. `setup_caretaker_key`
  9. `caretaker-on`
  10. `start_service` (one restart)
  11. `start_model`
  12. kiosk
  13. `summary`

  A failure in steps 6–8 stops the script. By then Garrix is installed but not restarted, so re-running is the fix: say so in the `die` text (`… run the same command again`).
- [ ] **Step 4: Run them; they pass.** Then run the Done checks.
- [ ] **Step 5: Commit**: `install.sh --caretaker: model, key, caretaker on, health check, uninstall`

### Task 4: README and follow-ups

**Files:**
- Modify: `README.md` ("Install" flag list, "Caretaker model", "Caretaker outposts" step 1, "What the installer sets up" table), `install.sh` help header, `docs/superpowers/plans/2026-12-03-caretaker-4-followups.md`
- Create: `docs/superpowers/plans/2026-12-03-caretaker-5-followups.md`

- [ ] **Step 1: README.**
  - "Caretaker model" leads with `curl … | sudo sh -s -- --caretaker` (adding `--kiosk --receive-journals` if those were used the first time). Say what it does, what it pins (llama.cpp b12774 and Qwen3.5-2B Q4_K_M from unsloth, both checksum-checked), the glibc-2.38 rule and its source-build fallback, the time and the disk space needed (about 1.5 GB), and that a re-run upgrades and keeps the key. Then give the turn-off and remove steps (`--uninstall` now covers it).
  - Keep the steps for doing it by hand, short, under "By hand".
  - Drop "Part 5 will add…". Keep the "Not verified yet" note about tool calling on the real Pi.
  - In "Caretaker outposts", step 1 becomes "the installer printed the line (or make the key by hand: …)".
  - Add rows to the table for `/usr/local/lib/garrix-llama/`, `/usr/local/share/garrix-model/`, `garrix-model.service` and `caretaker_key`.
- [ ] **Step 2: Follow-ups.**
  - Mark part 4's owner check "run `garrix eval` on the Pi" as unblocked by `--caretaker`.
  - The new part 5 file lists the owner checks on the real Pi:
    1. Run `--caretaker` on Pi OS trixie and check the prebuilt path.
    2. Note the time a source build takes on bookworm, if the Pi still runs it.
    3. `systemctl status garrix-model` memory under the 3 GB cap.
    4. The first `garrix ask`.
    5. `garrix eval`.
  - Also list: bumping `LLAMA_TAG` and the model pin is a manual edit of the constants in `install.sh` with new checksums.
- [ ] **Step 3: Run the Done checks.**
- [ ] **Step 4: Commit**: `README: install the caretaker with --caretaker`
