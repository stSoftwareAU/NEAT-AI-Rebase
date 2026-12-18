## Summary

I benchmarked candidate ranking inside verdict construction. The experiment lost, so the current implementation is kept: nothing under `rebase/src/` changes. Every production consumer reads the complete ordered `Verdict`, so a winner-only linear selection path would have no caller. At the default cohort cap of 8, sorting lightweight indices and permuting once is no faster. It adds an allocation that the stable sort does not need, and ranking is under 0.1% of the enclosing scripted `judge` call. This PR adds the release-mode `rank_bench` example, deterministic differential tests against a verbatim copy of the pre-change code, and the write-up in `docs/candidate-ranking-benchmark.md`. Closes #165.

## Spec

### Intent and Rationale

- The issue asked whether ranking scored candidates by moving indices instead of 184-byte `ScoredCandidate` values pays off, without losing the full ordered list. The answer is measured, not assumed, so the decision rests on the data in the doc.
- Consumer check, done before any benchmarking:
  - `rebase/src/cli.rs` journals the whole `Verdict` (`Record::Verdict`) and stores it in `rebase.json`.
  - `Verdict::authoritative_best` reads `candidates.first()`.
  - `rebase/src/report.rs` reads the journalled `candidates`.
  - None of them needs only the winner.

### Essential Design Decisions

- **Production is unchanged.** The issue says "If the experiment loses, record the result and keep existing behaviour." So the production code is itself the pre-change implementation. The verbatim copies (`build_verdict_ranked`, `judge_cohort_ranked` in `rebase/examples/rank_bench/ranking.rs`) exist so the reference and the experimental ranker run through identical surrounding code. They are test and benchmark code only.
- **The benchmark lives in an example (`examples/rank_bench/`), not a `#[cfg(test)]` module.** That way its counting `#[global_allocator]` affects only the benchmark binary. The shared `ranking.rs` is compiled into both the example and the integration test via `#[path]`.
- **The comparator exists once in `ranking.rs` (`order`) and both rankers use it.** It is a frozen copy of the production comparator. The differential tests fail if the two ever disagree.
- **"Worker counts" has nothing to hold equal.** Neither `judge` nor `judge_cohort` takes a worker count, so every arm simply uses the same single `scripted` backend.

### Undiscoverable Facts

- Intent revalidation: clear — reviewed Develop@112469e1ffd6 — since 2026-12-17T23:22:13Z (issue opened) — 0 overlapping, 0 cited by an owner, 0 delivered by this issue. Classification: **actionable**.
- The size-64 `verdict/legacy` slowdown (about 3x) shows up only on even repeats, when that arm runs straight after the `rank/*` batches. On odd repeats, with the arms in reverse order, the two match. This is an arm-order artefact observed in the per-repeat JSON, not a ranking effect.
- Host: Linux 6.18.15 aarch64 guest (CPU implementer 0x61), 7 vCPUs, 15 GiB, shared with other jobs. Toolchain: rustc 1.99.1.

## Evidence

Backend-only change; the evidence is the test and benchmark output.

```mermaid
flowchart LR
    R[fixed scorer outputs] --> P[production judge / judge_cohort]
    R --> L[pre-change copy + legacy_rank]
    R --> I[pre-change copy + indexed_rank]
    P & L & I --> D{identical Verdict, JSON, f64 bits, errors?}
```

Benchmark (indicative only — shared, parallel host; nothing gates CI on timings). `cargo run --release --example rank_bench -- --sizes 8,64,512,4096 --repeats 7 --seed 165`, then again with `--seed 683 --ties 3`:

| size | rank indexed/legacy (run 1 / run 2) | verdict indexed/legacy | rank share of `judge` | sort scratch legacy → indexed |
| --- | --- | --- | --- | --- |
| 8 | 0.987 / 1.476 | 0.942 / 1.046 | 0.06% / 0.09% | 0 B → 64 B (+1 alloc) |
| 64 | 0.793 / 1.224 | 0.319 / 0.374 (arm-order artefact) | 0.24% / 0.44% | 11 776 B → 512 B |
| 512 | 0.564 / 1.093 | 0.906 / 0.768 | 0.80% / 0.86% | 94 208 B → 4 096 B |
| 4096 | 0.706 / 0.616 | 1.064 / 0.758 | 1.12% / 1.41% | 753 664 B → 32 768 B |

Full tables (median, min, max, mean ± sd, allocations, bytes and peak live bytes per arm), the reproduce commands and the "revisit when" condition are in `docs/candidate-ranking-benchmark.md`.

Owner step: a quiet-machine rerun of the same two commands is the only way to get timing figures that do not come from a shared host. It would not change the decision, which rests on the default cohort size and the allocation counts.

## Acceptance Criteria

<!-- vibe-spec-review inputs="diff+issue-body" -->

- **met** — Add deterministic Rust differential tests against the pre-change implementation kept in test or benchmark code. — evidence: `rebase/tests/verdict_ranking_differential.rs` (11 tests, including `empty_cohort_has_no_candidates_and_no_winner`, `singleton_winning_candidate_is_the_winner`, `tied_scores_order_by_label_ascending`, `indexed_rank_breaks_full_ties_by_original_position`, `threshold_equality_is_not_a_win_but_just_below_is`, `missing_baseline_result_is_an_error_in_every_arm`, `missing_candidate_result_names_the_first_in_cohort_order`, `provisional_cohort_winner_rejected_on_verification`, `seeded_sweep_all_arms_agree`); existing suite run via `./quality.sh` — reviewer: met
- **met** — Add a reproducible release-mode Rust benchmark using synthetic fixtures. — evidence: `rebase/examples/rank_bench/main.rs`, `rebase/examples/rank_bench/ranking.rs`, results in `docs/candidate-ranking-benchmark.md` — reviewer: met
- **met** — Include the evidence in the PR. — evidence: `docs/candidate-ranking-benchmark.md`, this summary, `README.md` docs table — reviewer: partial — reason: the reviewer flagged that the size-64 gap was called "noise" and that the "under 0.5% of resident cohort" claim was unmeasured. Commit b07e7ce reworded the gap as the arm-order artefact shown by the per-repeat data and removed the unmeasured claim.
- **unrequested** — `provisional_cohort_winner_confirmed_on_verification` test — reviewer: unrequested — reason: it mirrors the requested rejected-on-verification case, so both outcomes of the verification step are compared.
- **unrequested** — "Revisit when" section in `docs/candidate-ranking-benchmark.md` — reviewer: unrequested — reason: it records the condition under which the losing experiment is worth re-running.

## Standards Review

<!-- vibe-standards-review inputs="diff+CODING-STANDARDS.md" -->

- **clean** — The repository has no `CODING-STANDARDS.md`. The review used `CONTRIBUTING.md` and `README.md`, and found no rule labelled "by review only". What it checked:
  - Comments explain why, and tests are named for behaviour.
  - Public items carry `///` docs (`SplitMix64` docs added after review).
  - No `rebase/src/**` change, so scorer authority, champion immutability, idempotence and fail-closed are untouched.
  - No new third-party dependency, and no core-owned scripts touched.
  - Every test named in the doc exists, and no stub is more permissive than the callee.
  - No existing test was edited.

## Test Plan

- Added `rebase/tests/verdict_ranking_differential.rs` (11 tests). It compares production `judge`/`judge_cohort`, the verbatim pre-change copy and the index ranker. Each comparison covers the `Verdict`, its serialised JSON, the f64 bit patterns (including the verification fields) and exact `ScorerError` values. Every case also asserts hand-computed literals.
- Production code is unchanged, so these tests pin current behaviour and are expected green on the base branch as well. No existing test was edited.
- `cargo test -p neat-ai-rebase -q --test verdict_ranking_differential`: 11 passed.
- `./quality.sh < /dev/null` on 5d368f6 passed: "All quality checks passed!", covering fmt, clippy `--all-targets` and the full workspace suite. The only later commit, b07e7ce, edits only `docs/candidate-ranking-benchmark.md`, which `markdownlint-cli2` reports clean.

Not done or not checked: timings come only from the shared container host. The `rank_bench` example is run by hand and never in CI, by design. The `report.rs` table output was not compared differentially; it reads the journalled `Verdict`, whose JSON is compared.

🤖 Generated with [Claude Code](https://claude.com/claude-code)
