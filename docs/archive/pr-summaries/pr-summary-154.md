## Summary

I benchmarked NEAT-AI-scorer's `--cohort` mode (scorer #683) against the
default directory call, using real Rebase cohorts. The result was positive and
repeated across both seeds, so it is retained. A new flag, `--cohort-scoring
<BOOL>`, defaults to `true`. With it on:

- the authoritative cohort is scored with `--cohort`;
- a winner is confirmed by an ordinary paired directory pass of champion and
  winner (`verify/`) before anything is published;
- a scorer that exits non-zero during cohort scoring is rescored once on the
  ordinary pass.

`--cohort-scoring false` restores the old single ordinary pass. Screening is
unchanged. Closes #154.

## Spec

### Intent and Rationale

- Rebase cohorts are near-clones of the champion (Forest grafts, Ockham
  removals, prefixes, a bundle). That is the shape `--cohort` shares activation
  work across, so the authoritative pass was the one place where cost could
  actually fall.
- The ordinary directory call stays the final authority. The cohort pass ranks
  the cohort, and the paired champion + winner pass decides publication. The
  paired pass costs one two-creature run, and it was included in every timing
  below.

### Essential Design Decisions

- `ScorerMode::Cohort` is **not** authoritative. `judge` still refuses
  anything but `Full`. `judge_cohort` (`rebase/src/scorer.rs`) is the only path
  that uses it, and it withdraws the winner (`winner: None`) when the paired
  `Full` pass does not confirm a delta above `--min-improvement`.
- The baseline checksum is checked twice: by `stage()` on the cohort pass, and
  again on the bytes copied into `verify/`. Only `*.json` files directly inside
  `verify/` are removed before the copy; nothing else there is touched.
- The published score tag carries the winner's cohort-pass numbers. The #683
  contract makes them bit-identical to scoring that creature alone. The
  paired-pass numbers are recorded in the new optional `Verdict.verification`.
  `verification` is an added optional field (`serde(default)`): old
  `rebase.json`/journal verdicts still parse, so the old shape is read rather
  than a key being bumped. The test
  `an_old_verdict_without_verification_still_parses_and_new_ones_round_trip`
  covers this.
- Assumptions:
  - "Same deadline" is read as the same work under the same wall-clock
    measurement, and is reported as score delta per elapsed second.
  - The bench (`rebase/examples/cohort_bench.rs`) is kept as the reproduction
    harness for the recorded evidence, because the result was positive.

### Undiscoverable Facts

- Intent revalidation: clear — reviewed Develop@1659f5b115c2 — since
  2026-12-07T00:54:51Z (issue opened) — 0 overlapping, 0 cited by an owner, 0
  delivered by this issue. Classification: **actionable**.
- Measured on a scorer built from NEAT-AI-scorer `Develop` @ `00734b0`
  (v1.1.116, neat-core v0.31.8), on CPU (`--gpu=off`), on a shared 7-vCPU
  container. The timings are indicative and gate nothing.
- The scorer falls back inside itself for cohorts it cannot host (for example
  `--cost MAE`). That fallback measured 1.12–1.14× of directory time; such
  callers can pass `--cohort-scoring false`.

## Evidence

Backend/CLI change. Full record: `docs/cohort-scoring-experiment.md`. Raw
per-repeat lines: `docs/experiments/cohort-154-seed154.jsonl` and
`docs/experiments/cohort-154-seed683.jsonl`.

The fixture is a public synthetic production-scale champion (7 801 neurons,
65 687 synapses) with 20 000 records. Forest patches and Ockham removals were
built through the real `rebase()` and `stage()`. Each configuration ran 5
repeats with alternating order. Median wall times, seed 154 / seed 683:

| Config (creatures) | cohort / directory | cohort + paired verify / directory |
|---|---|---|
| `forest-2` (4) | 0.29× / 0.27× | 0.75× / 0.27× (no winner, so no verify) |
| `forest-8-cap8` (9, default cap) | 0.23× / 0.25× | 0.48× / 0.50× |
| `mixed-8-uncapped` (16) | 0.25× / 0.26× | 0.38× / 0.41× |
| `forest-16-uncapped` (32) | 0.22× / 0.21× | 0.30× / 0.29× |
| `forest-8-cap8` with `--cost MAE` (scorer fallback) | 1.12× / 1.14× | — |

Every repeat in both seeds had:

- ordering parity and winner parity between the two modes;
- a maximum relative score difference of at most 1.1e-9;
- agreement from the paired verification whenever there was a winner;
- an identical baseline checksum.

Every MSE cohort + verify run was faster than every directory run of the same
configuration and seed.

```mermaid
flowchart LR
    S[stage cohort, baseline checksum] --> C[--cohort pass]
    C -->|winner| V[verify/: champion + winner, checksum] --> P[ordinary paired pass]
    P -->|confirmed| U[publish]
    P -->|not confirmed| H[hold]
    C -->|no winner| H
    C -. non-zero exit .-> O[ordinary pass once]
    P -. non-zero exit .-> O
```

## Test Plan

The new tests were written first. They failed to compile against the base,
because `ScorerMode::Cohort`, `Verdict.verification` and `judge_cohort` did not
exist yet. They pass at the head.

- `rebase/src/scorer.rs` (new tests in `mod tests`):
  - `a_cohort_winner_is_confirmed_by_the_paired_full_pass` uses different
    cohort and full scores to prove that the `Full` pass fills
    `verification`. It also checks the call order `[Cohort, Full]`, that
    `verify/` holds only `baseline.json` and the winner, that a stale `.json`
    is removed, and that a non-JSON file survives.
  - `a_winner_the_full_pass_does_not_confirm_is_withdrawn`
  - `no_cohort_winner_means_no_second_pass`
  - `cohort_mode_is_not_authoritative_and_judge_refuses_it`
  - `the_external_scorer_passes_cohort_only_in_cohort_mode` (Unix only) uses
    shell stubs that follow `rust_scorer`'s contract: a stem-keyed JSON map,
    and an "old" stub that exits 2 with `error: unexpected argument
    '--cohort' found`. The test asserts that this cause text appears in
    `ScorerError::Failed`.
  - `an_old_verdict_without_verification_still_parses_and_new_ones_round_trip`
- `rebase/src/cli.rs` (new tests):
  - `the_default_run_scores_as_a_cohort_and_confirms_the_winner`
  - `a_scorer_that_rejects_cohort_is_rescored_on_the_ordinary_pass`
  - `cohort_scoring_off_keeps_the_single_ordinary_pass`
  - `cli_parses_the_documented_invocation` was extended to check the default
    (`true`) and `--cohort-scoring false`.
- Existing tests edited:
  - `rebase/tests/ockham_reentry.rs::every_outcome_is_journalled_with_provenance`
    now expects `verdict["mode"] == "cohort"` instead of `"full"`. The new
    default makes the old value untrue. The test still checks that the
    champion checksum is journalled, and now also asserts
    `verification.confirmed == true` and `verification.mode == "full"`.
  - Every `Cli { .. }` literal gains `cohort_scoring: true`, in the
    `cli.rs` harness, `forest_reentry.rs`, `ockham_reentry.rs`,
    `patch_depth_limit.rs`, `race_conditions.rs`, `result_messages.rs` and
    `screen_budget.rs`. `screen_budget.rs`'s `ByMode` scorer routes `Cohort`
    like `Full`.
  - No assertion was removed. `race_conditions.rs`'s
    `verdict.mode == "full"` still holds, because it calls `judge`
    directly.
- `./quality.sh < /dev/null` passed on the final head: fmt, clippy with
  `-D warnings`, every test suite, doc build, shellcheck and actionlint.

## Not done / not checked

- Not measured: the private production champion and corpus; GPU (`--gpu
  auto`) routing; sampled screen passes. The small-shape run was a 2-repeat
  smoke check only and is not recorded as evidence.
- The fallback on a non-zero exit also fires when the paired pass fails. A
  genuine scorer fault therefore costs one more ordinary pass before the run
  fails closed.

🤖 Generated with [Claude Code](https://claude.com/claude-code)
