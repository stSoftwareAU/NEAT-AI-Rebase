## Summary

Cargo output that this checkout owns is now reclaimed automatically. On success
or failure it goes when the build exits; after an interruption it goes on the
next run. Caller-provided and shared targets, legacy `target/`, installed
binaries, toolchains, training data and run output are left alone.
Reclaims and preserved caller/shared targets are logged. A legacy `target/`
is kept silently in owned mode; builds just bypass it.

This PR adopts NEAT-AI-core's canonical `scripts/cargo-build-cleanup.sh`
(core `6eff108772`, `705ab2a598`) beside a byte-identical re-copy of
`scripts/runlib.sh`. It also:

- routes `./quality.sh` through the helper;
- makes the family-sync job refresh the new helper before `runlib.sh`, which
  sources it;
- adds hermetic owned- and shared-target coverage to `scripts/test-runlib.sh`.

Closes #152.

## Spec

### Intent and Rationale

- I checked the entry points:
  - `scripts/runlib.sh` is the production install/run path.
  - `./quality.sh` is the direct build path.
  - `family-pins.sh` (`cargo update`) and `generate-sbom.sh`
    (`cargo cyclonedx`) write no build output.
- Before this PR, `runlib.sh` deleted `target/` only after a successful install.
  A failed build kept `target/`, and an interrupted build had no next-run
  cleanup. `quality.sh` never reclaimed its clippy/test/doc output.
- The issue asks to reuse the current helper. Core's copy contract forbids
  editing `runlib.sh` downstream, so the fix is to adopt core's helper rather
  than write a local one.

### Essential Design Decisions

- `scripts/runlib.sh` and `scripts/cargo-build-cleanup.sh` are byte-identical
  to NEAT-AI-core `Develop`. Never edit either one here.
- `version-increment.yml` refreshes the helper *before* `runlib.sh`, and stages
  it in the same commit. Otherwise a later sync could land a `runlib.sh` that
  sources a missing file. `rebase/tests/family_sync.rs` enforces this.
- Without `CARGO_TARGET_DIR`, every `quality.sh` run now builds from cold. Fleet
  hosts that export a shared `CARGO_TARGET_DIR`, as this worker does, keep
  their cache because that target is preserved.
- CI (`ci.yml`) still runs cargo directly. Its runners are ephemeral, so I left
  it alone.

### Undiscoverable Facts

- Intent revalidation: clear — reviewed Develop@f009c4584f70 — since 2026-12-05T07:00:39Z (issue opened) — 0 overlapping, 0 cited by an owner, 0 delivered by this issue. Classification: **actionable**.
- Core shipped the helper today in NEAT-AI-core `6eff108772` ("Clean owned
  Rust build artefacts across build and run entry points") and `705ab2a598`.
  Both are from the same NEAT-AI#4212 effort.

## Evidence

This is a backend/CLI change with no UI.

```mermaid
flowchart TD
    A["runlib.sh / quality.sh / wrapper"] --> S["sweep: reclaim up to 32 abandoned<br/>owned run-* (skip locked, unmarked, symlinked)"]
    S --> Q{"CARGO_TARGET_DIR / CARGO_BUILD_TARGET_DIR set,<br/>or Cargo target ≠ checkout target/?"}
    Q -- yes --> P["preserve and log<br/>'preserving operator/shared target'"]
    Q -- no --> R["locked .rust-build-targets/run-*/target"]
    R --> B["cargo build / test / doc"]
    B -- "success, failure, INT/TERM/HUP" --> X["EXIT trap: reclaim and log bytes"]
    B -- "SIGKILL / host loss" --> S
```

- **Real owned build.** I ran
  `env -u CARGO_TARGET_DIR … bash scripts/cargo-build-cleanup.sh "$PWD" -- cargo check -p neat-ai-rebase`.
  It built into `.rust-build-targets/run-O0fRRu0z/target` (101M) and logged
  `Rust cleanup: reclaimed 105283584 bytes from …/.rust-build-targets/run-O0fRRu0z`.
  The scratch root was empty afterwards.
- **Real shared target.** `./quality.sh` ran under the worker's shared
  `CARGO_TARGET_DIR` and logged
  `Rust cleanup: preserving operator/shared target /var/tmp/vibe-cargo-target/NEAT-AI-Rebase-6e04d97f`.

**Deletion inventory.** All deletion is done by core's copied
`_cargo_cleanup_reclaim`. It removes only a `run-*` directory under
`.rust-build-targets` that has the `neat-ai-cargo-build-v1` owner marker and a
lock it can take. Everything else is kept:

- locked (active) runs;
- unmarked or symlinked runs, and a symlinked scratch root;
- caller and Cargo-configured targets;
- legacy `target/` (kept without a log line; see Not done);
- `$CARGO_HOME` artefacts and stamps, toolchains, training data, and run output
  (`runs/`, `rebase.json`, `experiments.jsonl`).

## Test Plan

- `scripts/test-runlib.sh` (edited existing test):
  - It now runs `runlib.sh` from a fixture copy of the manifests rather than
    the real checkout. It also clears `CARGO_TARGET_DIR`,
    `CARGO_BUILD_TARGET_DIR` and `NEAT_CARGO_CLEANUP_ROOT`.
  - No assertion was removed. The stale-stamp case also asserts that the
    Cargo-configured outside target is preserved.
  - New cases:
    - (a) the already-installed fast path sweeps an abandoned owned run and
      runs no cargo;
    - (b) a failed build in owned mode is routed into `run-*/target` and
      reclaimed, while legacy `target/` and the install stay untouched;
    - (c) a caller's `CARGO_TARGET_DIR` is used and preserved;
    - (d) and (e) the wrapper reclaims after success and after exit 7, and the
      exit status propagates;
    - (f) a locked run survives until its lock is released;
    - (g) an unmarked run survives;
    - (h) a usage error exits 2.
  - Result: 44 passed, 0 failed, including a re-run with
    `CARGO_TARGET_DIR=/tmp/should-be-ignored` to show the test is hermetic.
- `rebase/tests/family_sync.rs` (edited existing tests, all assertions kept):
  - The three existing sync tests now also require the cleanup helper:
    - `version_increment_syncs_the_helpers_before_it_bumps` requires it to be
      fetched;
    - `version_increment_commits_the_refreshed_copies_with_the_bump` requires
      it to be staged;
    - `copied_helpers_refuse_an_unknown_argument` requires it to refuse an
      unknown argument.
  - `cleanup_order_check_accepts_helper_first_only` is new and checks the order
    rule's helper on good, reversed, commented-out and missing-helper inputs.
  - `version_increment_refreshes_the_cleanup_helper_before_runlib` is new and
    applies that rule to the committed workflow.
- `rebase/tests/version_release_workflows.rs`:
  `version_increment_watches_every_gated_path` now also requires
  `scripts/cargo-build-cleanup.sh` in the gated paths.
- `timeout 1700 ./quality.sh < /dev/null` passed on the final code commit. It
  covered bash syntax, ShellCheck (including both copied helpers), the runlib
  contract (44 passed), the #140 auditor tests, actionlint, cargo-deny, fmt,
  clippy, workspace tests (361 passed across 27 test binaries) and the doc
  build.
- `markdownlint-cli2 README.md CONTRIBUTING.md` reported 0 issues.

**Not done:**

- An actual SIGKILL of a running build was not staged. Next-run recovery is
  shown instead with an abandoned-run fixture in the helper's own on-disk
  format, in cases (a) and (f).
- Only Linux (`flock`) was exercised. The macOS Perl locking fallback was not
  run.
- Verified gap, behaviour change: before this PR `runlib.sh` deleted the
  checkout's `target/` after a successful install. Core's helper never
  touches `target/`. In owned mode it keeps an unmarked legacy `target/`
  without a log line, so a `target/` left by an earlier failed build is no
  longer reclaimed by the next successful install. The copied helpers cannot
  be edited here. The follow-up belongs in NEAT-AI-core: log, or one-time
  reclaim, a legacy `target/`, then re-sync. README now documents the manual
  `rm -rf target`.
