# PR summary — Issue #164

## Summary

`neat_ai_rebase::creature::sort_synapses_canonically` is now a re-export of
NEAT-AI-core's public `sort_synapses_canonically` (delivered by
stSoftwareAU/NEAT-AI-core#1030, released in core v0.46.12). The duplicate body
(a `HashMap<String, usize>` index and a per-comparison `sort_by_key`) is gone.
The public path and every caller (`ockham.rs`, `forest.rs`, `fixtures.rs`) are
unchanged. To reach the shared API, the `neat-core` pin moves from `v0.45.1` to
`v0.46.13` through `scripts/family-pins.sh`, the repository's normal family-pin
flow. The pre-change sorter is kept verbatim in example code for differential
tests and a release-mode benchmark. The benchmark shows a reproducible gain
with no material regression, so the change is retained. Part of #164.

## Spec

### Intent and Rationale

- Rebase restated core's canonical wire-order rule (creature_validate rule 25),
  so the rule had two owners. Now it has one, the core sorter. Core's version
  also builds each key once (`sort_by_cached_key`) instead of on every
  comparison.
- Core's key gives the same results as the old one. Listed neurons win and a
  later duplicate UUID overwrites an earlier one. `input-N` resolves only in
  its canonical spelling and only below `input`. Anything else is `usize::MAX`
  and sorts last. The sort is stable, so duplicate triples keep their order.

### Essential Design Decisions

- A `pub use` re-export, not a forwarding wrapper. It keeps the path
  `neat_ai_rebase::creature::sort_synapses_canonically` and the signature
  `fn(&mut CreatureExport)`.
- The legacy copy lives in `rebase/examples/sort_bench/legacy.rs`. The bench
  and the test share it, following the existing `rank_bench` pattern, so it is
  not in the library.
- Real replays cannot be pointed at the legacy sorter without a test-only seam
  in production, which the standards forbid. So the replay layer checks two
  things. First, every replay output is a fixed point of both sorters. Second,
  golden literals (labels, checksums, applied ids, winner, scores) were
  recorded with the old body on the bumped core and still pass unchanged after
  the swap. Labels, checksums, applied ids, ranking order and the winner are
  exact; the checksums cover every synapse in order, so they prove both sorters
  built byte-identical creatures. Scores are pinned to a relative tolerance of
  1e-6 rather than exact bits, because they pass through the platform's `f32`
  maths library and the low bits differ between the machine that
  recorded them and the Linux CI runner (exact-bit goldens failed in CI on
  every commit of this PR).

### Undiscoverable Facts

- `Intent revalidation: clear — reviewed Develop@45f34c4082b8 — since 2026-12-17T23:22:12Z (issue opened) — 0 overlapping, 0 cited by an owner, 0 delivered by this issue`. Classification: **actionable**.
- The dependency stSoftwareAU/NEAT-AI-core#1030 is closed. It was merged as PR
  #1032 (`3516556c`) and released as `v0.46.12`. `v0.46.13` is core's newest
  release, and re-running `./scripts/family-pins.sh` on the head changes
  nothing.
- A periodic worker "WIP checkpoint" commit (`8ecf5ee`) holds most of the code.
  Later commits on the branch refine it.

## Evidence

This is a library, test and benchmark change. It has no UI.

```mermaid
flowchart LR
    O[ockham::apply / fixtures / forest tests] --> R[neat_ai_rebase::creature::sort_synapses_canonically]
    R -- pub use --> C[neat_core::sort_synapses_canonically v0.46.13]
    L[examples/sort_bench/legacy.rs<br/>pre-change copy] -. differential tests + bench .-> C
```

Full benchmark tables, commands, toolchain (`rustc 1.99.1`) and hardware
(7-vCPU aarch64 guest) are in `docs/canonical-sort-benchmark.md`. The command
is `cargo run --release --example sort_bench -- --sizes 100,1000,10000,100000 --repeats 7 --seed 164`.
It was run twice per state. Medians are in µs, with the min–max range in
brackets. These are **indicative only**: the host is shared and runs other
work in parallel (load average about 6). They never gate CI.

| Scope | Size, order | Before (2 runs) | After (2 runs) | Allocs/op before → after |
| --- | --- | --- | --- | --- |
| sort | 100,000 random | 227,602 / 223,157 | 17,429 / 16,335 | 832 → 2 |
| sort | 100,000 appended | 31,018 / 32,504 | 11,003 / 11,946 | 832 → 2 |
| sort | 100,000 sorted | 9,410 / 9,192 | 4,935 / 5,822 | 832 → 2 |
| replay (`ockham::apply`) | 100,000 random | 494,715 / 532,958 | 303,249 / 253,245 | 818,915 → 818,086 |
| replay (`ockham::apply`) | 100,000 sorted | 374,658 / 359,928 | 295,472 / 321,526 | 818,915 → 818,086 |

- The sort alone is faster in all 24 size × order cells in both runs.
- Bytes per sort fall about 60% (8,038,459 → 3,225,608 at 100K).
- Peak memory for the replay is unchanged.
- Replay time is lower in 22 of 24 cells. The two higher cells are sorted
  input, where the sort is only 2–5% of a replay, and they sit within the
  variation of the unchanged `sort/legacy` control arm.

## Acceptance Criteria

<!-- vibe-spec-review inputs="diff+issue-body" -->

- **partial** — Add deterministic Rust differential tests against the pre-change implementation kept in test or benchmark code. Compare full serialized creatures, validation outcomes, checksums, replayed patch IDs, winner and scores. Cover input indices, missing endpoints, duplicate triples, IF branch roles and partially sorted graft and pruning fixtures. Compare complete ordered results and errors exactly, including floating-point bit patterns wherever applicable. Use fixed seeds and identical inputs, worker counts and backend. Run the existing suite. — evidence: `rebase/tests/canonical_sort_differential.rs` (13 tests, including `input_indices_sort_numerically_not_lexicographically`, `unknown_and_malformed_endpoints_sort_last_in_stable_order`, `duplicate_triples_keep_their_original_order_and_fail_identically`, `if_branch_roles_sort_by_role_rank_condition_negative_positive`, `partially_sorted_graft_fixture_matches`, `pruning_fixture_with_bypass_edges_matches`, `seeded_sweep_matches_across_sizes_orders_and_seeds`, `engine_cohort_and_judge_verdict_match_the_recorded_goldens`, `cli_replay_matches_the_recorded_goldens_and_its_output_is_a_fixed_point`); existing suite run via `./quality.sh` — reviewer: met — reason: the reviewer noted that the goldens were recorded on the bumped core with the old sorter body. That isolates the sorter swap, which is the change under test. Other core v0.45.1 → v0.46.13 changes arrive through the ordinary pin flow, and the full existing suite passes on them. Remaining: the replay layer has no exact old-against-new score comparison. `observe()` runs only the production replay, and the legacy arm only re-sorts creatures that replay already produced, so the two sorters are never replayed and scored side by side under identical inputs and backend. Replay scores are checked against recorded goldens to a 1e-6 relative tolerance, because exact bits differ between platforms, so a different floating-point bit pattern can pass. An exact differential needs both sorters replayed and scored in the same run.
- **met** — Add a reproducible release-mode Rust benchmark using synthetic fixtures. Measure 100 to 100K synapses for sorted, appended and random order, including index construction and complete replay. Report the command, hardware, toolchain, repeated before/after timings with variability, allocations and peak memory. Measure the affected operation and its enclosing workload separately. Keep wall-clock thresholds out of CI. — evidence: `rebase/examples/sort_bench/main.rs`, `docs/canonical-sort-benchmark.md` — reviewer: partial — reason: the reviewer said the "before" replay could not be reproduced from the repository and that the hardware description was thin. The doc now gives the exact commands to restore the pre-change `creature.rs` on this branch and re-run, plus the full `lscpu` and `rustc -Vv` output. The CPU model is not reported by the guest (`Model name: -`).
- **met** — Include the evidence in the PR. Only retain changes with a reproducible benefit and no material regression on representative workloads. If the experiment loses, record the result and keep existing behaviour. Keep the change in Rust and preserve existing public contracts. — evidence: this summary's Evidence section, `docs/canonical-sort-benchmark.md` Decision section, `rebase/src/creature.rs` re-export — reviewer: met
- **unrequested** — README paragraph naming the `sort_bench` example next to `rank_bench` — reviewer: unrequested — reason: points readers at the benchmark evidence, as the README already does for `rank_bench`.

## Standards Review

<!-- vibe-standards-review inputs="diff+CODING-STANDARDS.md" -->

- **violation** — CONTRIBUTING.md "Dependencies": the `neat-core` pin is meant to move only through the family-sync step (`scripts/family-pins.sh`), not by hand — evidence: `rebase/Cargo.toml:29` — reason: fixed in this diff. The pin was moved by running `scripts/family-pins.sh` itself, which is the script the family-sync step runs. Re-running it on the head is a no-op, which shows `v0.46.13` is exactly what that flow selects. The issue requires consuming core's API "through the normal dependency flow", and the sorter cannot be reused without this pin.
- **clean** — The reviewer checked against CONTRIBUTING.md, because the repository has no CODING-STANDARDS.md. Compliant areas: full `///` docs on public items; comments that explain why; tests named for the behaviour they pin; no application-domain terminology; scorer final say, an unmodified champion and fail-closed handling all preserved; no new third-party dependency; the new test runs under `cargo test`; core-owned scripts untouched; no existing test expectation changed. CONTRIBUTING.md names no rule as enforced by review only. Two optional findings were fixed in this diff: the always-true base-canonical check in `partially_sorted_graft_fixture_matches`, and a contradictory comment in the seeded sweep. The "2 to 8%" versus "2 to 5%" wording in the doc was also fixed.

## Test Plan

- Added `rebase/tests/canonical_sort_differential.rs`: 13 tests comparing
  production against `legacy_sort_synapses_canonically`
  (`rebase/examples/sort_bench/legacy.rs`). Each compares JSON bytes, synapse
  lists with weight `to_bits`, the full `validate_creature` result and the
  checksum. The suite includes a seeded sweep (seeds 0–19 × sizes
  0/1/2/3/10/100/1000 × sorted/appended/random). Replay goldens are pinned
  through `engine::rebase` + `scorer::judge` (in-test MSE scorer) and
  `cli::run_with`.
- TDD order: the test was written and run against the old body on the bumped
  core (13 passed), then run again unchanged after the swap (13 passed). Final
  head: `cargo test --test canonical_sort_differential -q` passed, 13 tests.
- This is a refactor with identical outputs, so the differential tests are
  equivalence tests. They pass both with and without the swap by design.
- No existing test was edited. No worker-count setting exists on this path,
  because the sorter, the engine and the in-test scorer are single-threaded.
- `./quality.sh < /dev/null` exited 0 on the code head (`5a94305`). The gate
  covers shellcheck, fmt, clippy `-D warnings`, `cargo test --workspace` and
  `cargo doc`. The later commits change only the test fixture check, a comment
  and the doc. On them, the differential test and `cargo clippy`/`cargo fmt
  --check` passed, and `markdownlint-cli2 docs/canonical-sort-benchmark.md
  README.md` reported 0 issues.

Not done or not checked:

- No timing comparison was run on a quiet machine.
  Owner step: re-run `cargo run --release --example sort_bench -- --sizes 100,1000,10000,100000 --repeats 7 --seed 164`
  on a quiet host if quiet-machine numbers are wanted.
- Nothing else was skipped. `cargo deny check` ran inside `./quality.sh`.
