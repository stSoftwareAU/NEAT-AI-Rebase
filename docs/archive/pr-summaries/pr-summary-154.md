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
- `Verdict.baseline`, `candidates` and `winner` keep the preliminary cohort
  measurements as a record. Everything published or reported uses the paired
  ordinary pass instead, through `Verdict::authoritative_baseline`,
  `authoritative_best` and `authoritative_winner_result`: the emitted `score`
  and `error` tags, the `rebase` tag, the journal result line, the hold
  message after a rejected winner, and the `report` subcommand's best-candidate
  delta (`rebase/src/report.rs` reads `verification.delta` when the verdict
  carries one, confirmed or withdrawn, and the candidates' own delta otherwise). The scorer's #683 contract promises bit
  identity only where summation order is preserved, so the passes can differ
  and the final decision's numbers are the ones reported. The paired numbers
  are recorded in the new optional `Verdict.verification`.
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
  `--cost MAE`). `judge_cohort` cannot see that and still runs the paired
  confirmation, so the retained route measured 1.35–1.36× of directory time on
  that configuration (the bare cohort call alone was 1.09–1.14×). Such callers
  should pass `--cohort-scoring false`.
- Timings were re-recorded on this head with the fallback arm including
  the paired confirmation. They replace the earlier receipts.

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
| `forest-2` (4) | 0.29× / 0.28× | 0.72× / 0.28× (seed 683 had no winner, so no verify) |
| `forest-8-cap8` (9, default cap) | 0.24× / 0.23× | 0.45× / 0.43× |
| `mixed-8-uncapped` (16) | 0.28× / 0.26× | 0.42× / 0.44× |
| `forest-16-uncapped` (32) | 0.22× / 0.20× | 0.28× / 0.27× |
| `forest-8-cap8` with `--cost MAE` (scorer fallback, paired verify included) | 1.14× / 1.09× | 1.36× / 1.35× |

Every repeat in both seeds had:

- ordering parity and winner parity between the two modes;
- a maximum relative score difference of at most 1.2e-9;
- agreement from the paired verification whenever there was a winner;
- an identical baseline checksum.

In every MSE repeat the cohort + verify route was faster than the directory run
of the same configuration, seed and repeat.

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

- `rebase/src/scorer.rs` (new tests in `mod tests`), all asserting outcomes
  (the returned verdict, the numbers it carries, filesystem results) with
  distinct cohort and ordinary scripts, and no mock call order or counts:
  - `a_cohort_winner_is_confirmed_by_the_paired_full_pass` uses different
    cohort (0.50 / 0.90) and ordinary (0.40 / 0.55) scores. It proves the
    paired pass fills `verification`, that the cohort numbers stay on record,
    that the `authoritative_*` accessors return the paired numbers, that a
    stale `.json` in `verify/` is removed and that a non-JSON file survives.
  - `a_winner_the_full_pass_does_not_confirm_is_withdrawn` also checks that the
    authoritative numbers after a rejection are the paired ones.
  - `no_cohort_winner_means_no_second_pass` makes the ordinary pass fail, so a
    verdict only exists if no second pass ran.
  - `cohort_mode_is_not_authoritative_and_judge_refuses_it`
  - `the_external_scorer_passes_cohort_only_in_cohort_mode` (Unix only) uses
    shell stubs that follow `rust_scorer`'s contract: a stem-keyed JSON map
    (0.9 when asked for `--cohort`, 0.5 otherwise), and an "old" stub that
    exits 2 with `error: unexpected argument '--cohort' found`. It asserts the
    returned scores of `ExternalScorer::score_directory` in `Cohort` and
    `Full` mode, that the cause text appears in `ScorerError::Failed`, and
    that the old scorer still returns ordinary-mode scores. It records no
    argument log, call count or order.
  - `an_old_verdict_without_verification_still_parses_and_new_ones_round_trip`
- `rebase/src/cli.rs` (new tests, driven through `run_with` with separate
  cohort and ordinary scripts, asserting the emitted creature, `rebase.json`
  and the journal):
  - `a_confirmed_cohort_winner_is_published_with_the_paired_numbers`: cohort
    0.50 / 0.90, paired 0.40 / 0.55. The emitted `score`/`error` tags, the
    `rebase` tag and the journal line carry 0.40 → 0.55, never 0.90.
  - `a_cohort_winner_the_paired_pass_rejects_is_held_and_reported_from_the_paired_numbers`:
    nothing is emitted and the journal hold line reports the paired 0.40 and
    0.4004 and the "under the" threshold wording, not the cohort 0.90.
  - `a_scorer_that_rejects_cohort_is_rescored_on_the_ordinary_pass`
  - `a_failure_on_the_ordinary_pass_ends_the_run`
  - `cohort_scoring_off_keeps_the_single_ordinary_pass`: the cohort script
    fails if called.
  - `the_report_carries_the_paired_delta_of_a_confirmed_cohort_winner` and
    `the_report_carries_the_paired_delta_of_a_withdrawn_cohort_winner` run the
    differing cohort / paired fixtures through `run_with`, read the emitted
    journal with `report::read_one`, and assert the reported delta is the
    paired 0.15 (accepted) and 0.0004 (rejected), not the cohort 0.40.
  - `rebase/src/report.rs::tests::a_paired_verification_replaces_the_cohort_delta_and_legacy_verdicts_keep_theirs`
    covers verdict records with and without `verification`, so journals
    written before this change are reported as before.
  - `cli_parses_the_documented_invocation` was extended to check the default
    (`true`) and `--cohort-scoring false`.
- Existing tests edited:
  - `rebase/tests/ockham_reentry.rs::every_outcome_is_journalled_with_provenance`
    now expects `verdict["mode"] == "cohort"` instead of `"full"`. Obsolete
    base behaviour: a default run journals the verdict as mode `full`. Remaining
    behaviour: `full` is still journalled when `--cohort-scoring false` is
    given or when the run falls back to the ordinary pass, covered by
    `rebase/src/cli.rs::tests::cohort_scoring_off_keeps_the_single_ordinary_pass`
    and
    `rebase/src/cli.rs::tests::a_scorer_that_rejects_cohort_is_rescored_on_the_ordinary_pass`.
    The test still checks that the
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
