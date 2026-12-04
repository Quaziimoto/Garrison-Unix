<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# Caretaker part 5: follow-ups

Collected at the end of part 5 (`install.sh --caretaker`). Plan:
`docs/superpowers/plans/2026-12-03-caretaker-5-installer.md`.

## Owner checks on the real Pi

1. Run `install.sh --caretaker` on Pi OS trixie and check the prebuilt path.
2. Note how long a source build takes on bookworm, if the Pi still runs it.
3. Check `systemctl status garrix-model`: memory stays under the 3 GB cap.
4. Run the first `garrix ask`.
5. Run `garrix eval` (see the part 4 follow-ups).

## Not checked on real hardware

- The real b12774 prebuilt tarball's layout (`llama-b12774/llama-server` inside) is
  assumed, not checked. The installer stops with "nothing installed" if it differs.
- The source build uses `-DBUILD_SHARED_LIBS=OFF`. A real static build of b12774 on the Pi
  hasn't been tried.
- The README's "Caretaker model" text: llama-server now lives in
  `/usr/local/lib/garrix-llama/`, not `/usr/local/bin`. Check the README matches what the
  Pi ends up with.

## Maintenance

- Bumping `LLAMA_TAG` and the model pin is a manual edit of the constants in `install.sh`
  (tag, commit, both tarball sha256 values, model URL, sha256 and size), with new checksums.

## Found in review, not fixed in part 5

- ~~`setup_config` acts as root on paths in the garrix-owned `/etc/garrix`~~ and
  ~~a FIFO `caretaker_key.pub` hangs the installer~~: fixed on branch
  `install-symlink-safety` (2026-12-04). The secrets moved to `/etc/garrix.env` (root's
  own `/etc`; the old `/etc/garrix/env` is only warned about, never read: nothing was
  installed anywhere yet). The starter config is written as garrix, root chowns only the
  two directories themselves (`-h`, not recursive), and the key files are used only when
  they are plain files. A first attempt that moved the env file out and back was dropped
  in review: `mv` into a garrix-owned directory follows a planted link to a directory.
- ~~The model download doesn't resume~~: fixed on branch `model-download-resume`
  (2026-12-04). The `.part` is kept and resumed with `curl -C -`: within a run while each
  try gets further (up to 20 tries; a connection stalled for a minute counts as dropped),
  and on the next run otherwise. An HTTP error keeps the half. A half that can't be
  resumed (curl 33: ranges ignored; 36: file://) or that fails its checksum after resuming
  is downloaded once more from the start, at most once a run. HTTP 416 ends in exit 0
  and the checksum catches it. Not tried against Hugging Face's CDN yet: check on the Pi
  that a resume after Ctrl-C works.
