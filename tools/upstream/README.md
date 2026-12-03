# Catching up with KONTRA

CONTRA is an independent fork of DerpcatMusic/KONTRA. To take his later
work without his scope (other formats, UVI Lua, website, release CI,
telemetry), both ends of his change are first put into CONTRA's terms,
then the difference is replayed here.

**Last caught up to: KONTRA `1e44270642370bcc1ed51766f242bc5c8f899ce8`**
(2026-12-02). Use that as `OLD` next time, and update this line afterwards.

KONTRA rewrote its history in late November 2026 (it now publishes from a
monorepo), so commits before that are gone. If `OLD` ever stops resolving
again, take the upstream commit whose tree, run through the scope tool,
shares the most files with the last replay commit here: that is how
`4b2663484` was found to stand in for the vanished `01bfb8b59`.

## Steps

```bash
git remote add upstream https://github.com/DerpcatMusic/KONTRA.git   # once
git fetch upstream main
```

1. Make two scratch commits, KONTRA's old and new trees, each passed
   through the scope tool, the new one on top of the old:

   ```bash
   git worktree add -b xform-base ../xf OLD
   cargo run -p upstream-scope -- ../xf
   git -C ../xf add -A && git -C ../xf commit -qm "KONTRA OLD in CONTRA scope"
   git -C ../xf checkout -qb xform-main
   git -C ../xf rm -rq . && git archive NEW | tar -x -C ../xf
   cargo run -p upstream-scope -- ../xf
   git -C ../xf add -A && git -C ../xf commit -qm "KONTRA NEW in CONTRA scope"
   ```

2. On a branch off `main`, replay that one commit as a three-way merge:

   ```bash
   git cherry-pick xform-main
   ```

   Afterwards remove the scratch: `git worktree remove --force ../xf`,
   `git branch -D xform-base xform-main`.

3. Resolve conflicts, then let the compiler find what his new code brings
   back that CONTRA does not carry (UVI/SFZ paths, Lua widgets, Windows or
   macOS branches, anything that reaches the network). `cargo test
   --workspace` and `nix flake check` must pass.

4. The frameworks (`vendor/moose*`, `vendor/morf*`, `vello_cpu`, `glifo`, the
   `xim` crates, `accesskit_unix`, `matari-audio-drag-and-drop`)
   and `Cargo.lock` are left out of the transform: when KONTRA moves to new
   revisions of them, vendor those revisions: `cargo vendor` on KONTRA's
   own tree gives them at the revisions its lockfile pins; then point
   their sibling dependencies at `../<crate>` paths, keep only Linux
   targets, drop MORF's `reporting` feature (it posts errors to a remote
   endpoint) and re-apply CONTRA's X11 fixes in `vendor/moose-baseview`
   (see `docs/UPSTREAM_CANDIDATES.md`), the stderr "GPU ready" line in
   `vendor/morf-vello/src/host/initialization.rs` and the
   `MORF_ALLOW_CPU_ADAPTER` switch in `vendor/morf-vello/src/host/selection.rs`
   (the UI checks grep the one and need the other to reach lavapipe).

## What the scope tool does

`src/main.rs` lists it: it deletes what CONTRA does not carry, renames
kontra to contra, and keeps only Kontakt test data (two `.nki`, the KSP
conformance cases) from his tools folder.
