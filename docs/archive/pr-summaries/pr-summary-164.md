# PR summary — Issue #164

## Summary

This finishes Issue #164. PR #167 has merged: `neat_ai_rebase::creature::sort_synapses_canonically`
now re-exports NEAT-AI-core's sorter, and the old body survives as
`legacy_sort_synapses_canonically` in the benchmark code. It left two gaps:

1. The old and new sorters were never replayed and scored side by side.
2. The benchmark never timed a complete engine replay.

This PR closes both. It passes the canonical sorter into the Ockham replay and
the engine as an explicit `fn(&mut CreatureExport)` argument:

- `ockham::apply_with_sorter`
- `adapter::apply_with_sorter`
- `engine::rebase_with_sorter`

The production entry points `ockham::apply`, `adapter::apply` and
`engine::rebase` keep their signatures and pass core's sorter, so production
behaviour does not change. The differential test now replays and scores both
sorters in one run and compares the results bit for bit. `sort_bench` also
times a full `engine::rebase_with_sorter` run with each sorter. Closes #164.

## Spec

### Intent and Rationale

- The Ockham replay is the only production replay that sorts: `ablate_mean`
  and `collapse_identity` in `rebase/src/ockham.rs`. Forest patches never call
  the sorter. Passing the sorter in is the smallest change that lets a test or
  benchmark run the real replay with the pre-change sorter. The alternative was
  a copy of the replay pipeline in test code, which would be a second owner of
  the replay rule.
- Before this PR, replays were checked only against golden values recorded
  with the old sorter, and those golden scores carry a 1e-6 tolerance. Running
  both sorters in one run lets their outcomes and score bits be compared
  exactly, on identical inputs and the same in-test scorer.

### Essential Design Decisions

- The new functions take a plain `fn(&mut CreatureExport)`. Production always
  passes `crate::creature::sort_synapses_canonically`, so the sorter still has
  one owner, core. `validate_creature` still runs after the injected sort, so
  a sorter that breaks canonical order makes the Ockham replay be refused. It
  does not produce a candidate. The `a_divergent_sorter_is_detected_by_the_replay_differential`
  test proves this.
- The three new functions are public because integration tests and examples
  are separate crates. They add API alongside the existing calls and change no
  existing signature. Their only production callers are the wrappers that pass
  core's sorter.
- The engine benchmark arms start from a canonically sorted champion, because
  the engine refuses any other. So the `Order` column changes only the
  `sort/*` arms and `replay/production`, not the engine arms.

### Undiscoverable Facts

- `Intent revalidation: clear — reviewed Develop@032b5cf01a27 — since 2026-12-17T23:22:12Z (issue opened) — 0 overlapping, 0 cited by an owner, 1 delivered by this issue`.
  Classification: **partially superseded**, by this issue's own PR #167
  (`032b5cf`), which delivered the re-export, the legacy copy, the first
  differential tests and the benchmark. This PR implements what remained.
  PR #167's summary marked the differential criterion `partial`.
- A worker "WIP checkpoint" commit (`46d0a6b`) holds the benchmark arms and the
  doc-comment scoping. Later commits refine it.

## Evidence

This is a library, test and benchmark change. It has no UI.

```mermaid
flowchart LR
    P[engine::rebase / adapter::apply / ockham::apply] -- core sorter --> S["apply_with_sorter / rebase_with_sorter"]
    T[differential tests + sort_bench] -- legacy sorter --> S
    T -- core sorter --> S
    S --> O[Ockham replay: cleanup, sort, validate_creature]
```

Deterministic evidence comes from `rebase/tests/canonical_sort_differential.rs`
(16 tests, all passing). Three of them are new:

- `ockham_replay_with_each_sorter_is_identical`
- `engine_replay_and_verdict_with_each_sorter_are_identical`
- `a_divergent_sorter_is_detected_by_the_replay_differential`

Benchmark command:
`cargo run --release --example sort_bench -- --sizes 100,1000,10000,100000 --repeats 7 --seed 164`.
It was run twice. These timings are **indicative only**: the host is a shared
7-vCPU aarch64 guest running other work, with a load average of about 1. They
never gate CI. Full tables are in `docs/canonical-sort-benchmark.md`.

At 100,000 synapses, one complete engine replay with the core sorter compares
with the legacy sorter as follows:

- **Allocations:** 7,080,266 against 7,085,237, about 3.5% fewer bytes.
- **Peak memory:** the same, 104,521,387 bytes.
- **Time:** median ratios of 0.58 to 1.07.

Across all 24 run-and-size-and-order medians, core is faster in 15. The spread
(0.58 to 1.14) is host noise: with identical code, run 2 is 15 to 65% slower
than run 1 at 100 and 1,000 synapses. So the engine shows no measurable
change in time and slightly fewer allocations. The sort-only gain recorded by
PR #167 still stands (for example 225 ms down to 17 ms at 100,000 random
synapses), so the core sorter is kept.

## Acceptance Criteria

<!-- vibe-spec-review inputs="diff+issue-body" -->

- **met** — Add deterministic Rust differential tests against the pre-change implementation kept in test or benchmark code. Compare full serialized creatures, validation outcomes, checksums, replayed patch IDs, winner and scores. Cover input indices, missing endpoints, duplicate triples, IF branch roles and partially sorted graft and pruning fixtures. Compare complete ordered results and errors exactly, including floating-point bit patterns wherever applicable. Use fixed seeds and identical inputs, worker counts and backend. Run the existing suite. — evidence: `rebase/tests/canonical_sort_differential.rs::ockham_replay_with_each_sorter_is_identical`, `::engine_replay_and_verdict_with_each_sorter_are_identical`, `::a_divergent_sorter_is_detected_by_the_replay_differential`, plus the fixture tests from PR #167 in the same file; existing suite run via `./quality.sh` — reviewer: met
- **met** — Add a reproducible release-mode Rust benchmark using synthetic fixtures. Measure 100 to 100K synapses for sorted, appended and random order, including index construction and complete replay. Report the command, hardware, toolchain, repeated before/after timings with variability, allocations and peak memory. Measure the affected operation and its enclosing workload separately. Keep wall-clock thresholds out of CI. — evidence: `rebase/examples/sort_bench/main.rs` (`rebase/legacy` and `rebase/core` arms), `docs/canonical-sort-benchmark.md` "Complete engine replay" section — reviewer: met
- **met** — Include the evidence in the PR. Only retain changes with a reproducible benefit and no material regression on representative workloads. If the experiment loses, record the result and keep existing behaviour. Keep the change in Rust and preserve existing public contracts. — evidence: this summary's Evidence section and `docs/canonical-sort-benchmark.md`; `ockham::apply`, `adapter::apply` and `engine::rebase` keep their signatures and forward to core's sorter — reviewer: met
- **unrequested** — the public `ockham::apply_with_sorter`, `adapter::apply_with_sorter` and `engine::rebase_with_sorter` functions — reviewer: unrequested — reason: the issue asks for replayed patch IDs, winner and scores to be compared against the pre-change implementation on identical inputs, and that needs the real replay to accept the legacy sorter. The reviewer traced all three to criterion 1 and found no change in behaviour.

## Standards Review

<!-- vibe-standards-review inputs="diff+CODING-STANDARDS.md" -->

- **clean** — The reviewer checked against CONTRIBUTING.md, because the repository has no CODING-STANDARDS.md. No violations. Compliant areas:
  - full `///` docs with `# Errors` on the three new public functions;
  - the four preserved rules (scorer has the final say, the champion is never modified, idempotence via `is_present` before the sort, fail closed via `validate_creature` after the sort);
  - no new dependency, and no owned script edited;
  - the doc test table names only tests that exist;
  - the golden test's expected values are unchanged.

  CONTRIBUTING.md labels no rule "review only". The reviewer treated its three Style rules (comments say why, tests named for behaviour, no application-domain terminology) as review-enforced and found them compliant. One optional figure was wrong, "10 to 40%" run-to-run noise. It is corrected to 15 to 65% in this diff.

## Test Plan

- Added three tests to `rebase/tests/canonical_sort_differential.rs`. Each
  runs the production replay through `*_with_sorter` with
  `legacy_sort_synapses_canonically` and with `sort_synapses_canonically`.
  - **Ockham replay:** fleet-champion mean ablation and identity collapse;
    refusals (not hidden, non-finite mean) with identical error text; unknown
    uuids; and 20 synthetic cases at 100 and 2,000 synapses, with an assertion
    that at least one applies. It compares the whole `Result`, the JSON bytes,
    the bias and weight bits, and the added and removed uuids.
  - **Engine replay:** compares the equal `RebaseOutcome`s and each
    candidate's bytes and checksum. It also compares the `judge` verdicts
    (baseline, ranking and winner, with score and error bits), and asserts
    that both arms still match the goldens recorded with the old body. A
    400-synapse synthetic cohort of four removals is compared as well.
  - **Divergent-sorter control:** a sorter that reverses canonical order makes
    the Ockham enhancement `Incompatible` with `SORT_FAILURE` and
    `synapses not sorted`, while production applies it. This shows the
    comparison fails when the sorters differ.
- Edited one existing test, `engine_cohort_and_judge_verdict_match_the_recorded_goldens`:
  its body moved into `assert_observed_matches_golden`, and `observe` now goes
  through `observe_outcome`. Every expected value is unchanged, so no behaviour
  assertion was removed.
- This is a refactor with identical outputs, so the new differential tests are
  equivalence tests and pass by design. The divergent-sorter control is the
  test that goes red when the sorters differ.
- No production test needed fixture changes. The existing `ockham`, `engine`
  and `adapter` unit tests call the unchanged wrappers. `cargo test --lib`
  passed: 218 tests.
- `./quality.sh < /dev/null` exited 0 on the code head (`8ad08df`). The only
  later change is the corrected figure in `docs/canonical-sort-benchmark.md`,
  and `markdownlint-cli2` reports 0 issues on it.
- `cargo test --test canonical_sort_differential` passed: 16 tests.

Not done or not checked:

- No timing comparison was run on a quiet machine.
  Owner step: re-run `cargo run --release --example sort_bench -- --sizes 100,1000,10000,100000 --repeats 7 --seed 164`
  on a quiet host if quiet-machine engine timings are wanted. The 100,000
  engine cells were bimodal on the shared host.
- Nothing else was skipped.

🤖 Generated with [Claude Code](https://claude.com/claude-code)
