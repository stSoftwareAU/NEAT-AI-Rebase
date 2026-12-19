# Canonical synapse sorter benchmark (Issue #164)

## Decision

**Retained.** `neat_ai_rebase::creature::sort_synapses_canonically` is now a
re-export of NEAT-AI-core's `sort_synapses_canonically` (core v0.46.13). The
duplicate implementation in `rebase/src/creature.rs` is gone and the public
path, signature and every caller (`ockham.rs`, `forest.rs`, `fixtures.rs`) are
unchanged.

The benchmark shows a reproducible benefit and no regression on the
representative workload:

- the sort alone is 1.2x to 17x faster, depending on how out of order the
  synapse list is, at every size from 100 to 100,000 synapses, in both runs;
- it makes 2 allocations instead of 30 to 832 and about 60% fewer bytes;
- the enclosing replay (`ockham::apply`) allocates slightly less and is no
  slower; where the input is shuffled it is about 1.6x to 2.1x faster. Where
  the synapse list is already sorted or nearly so, the core sorter is only 2 to
  6% of a replay and the replay difference is within host noise.

Core's key is cached per synapse (`sort_by_cached_key`), so each endpoint is
resolved once. The pre-change `sort_by_key` resolved the two endpoint names
through a `HashMap<String, usize>` on every comparison, and built that map by
formatting `input-{i}` for every input.

## Equivalence

The pre-change body is kept verbatim as `legacy_sort_synapses_canonically` in
`rebase/examples/sort_bench/legacy.rs` (shared by the benchmark and the test).
`rebase/tests/canonical_sort_differential.rs` runs in CI. The direct tests
sort a clone with each arm and require identical `creature_to_json` bytes,
identical synapse lists (weights compared by `to_bits`), identical
`validate_creature` results (the whole `Result<(), CreatureFault>`, so error
text is compared) and identical `creature_checksum`. The replay tests go
further: both sorters are threaded through the production replay itself
(`ockham::apply_with_sorter`, `engine::rebase_with_sorter`) and replayed and
scored side by side in one run.

| Test | Covers |
| --- | --- |
| `input_indices_sort_numerically_not_lexicographically` | 12 inputs; `input-2` before `input-10`, literal order |
| `unknown_and_malformed_endpoints_sort_last_in_stable_order` | unknown uuid as from and as to, `input-3` beyond the width, `input-02`, `input-`, `input-+1`, and a neuron literally named `input-1` (the neuron wins); literal order and weight sequence |
| `duplicate_triples_keep_their_original_order_and_fail_identically` | duplicate `(from, to, type)` with different weights keep their order (literal weights); both arms give the same `DuplicateSynapse` fault |
| `if_branch_roles_sort_by_role_rank_condition_negative_positive` | one source feeding an IF neuron's condition, positive and negative roles in shuffled order; literal role order |
| `partially_sorted_graft_fixture_matches` | sorted champion with graft neuron and edges appended |
| `pruning_fixture_with_bypass_edges_matches` | sorted creature, neuron removed, bypass edges appended |
| `sorted_input_is_a_fixed_point_for_both_arms` | already-canonical list is left unchanged |
| `seeded_sweep_matches_across_sizes_orders_and_seeds` | seeds 0-19, sizes 0, 1, 2, 3, 10, 100, 1000, orders sorted / appended / random (420 creatures) |
| `large_synthetic_creatures_validate_after_sorting` | 1000-synapse creatures pass `validate_creature` after sorting, in every order |
| `ockham_replay_output_is_a_fixed_point_of_both_sorters` | `ockham::apply` output re-sorted by both arms is byte-identical; a scrambled copy sorts back to it |
| `ockham_replay_on_a_large_synthetic_creature_matches` | `ockham::apply` on a 400-synapse synthetic creature; output is a fixed point of both sorters |
| `engine_cohort_and_judge_verdict_match_the_recorded_goldens` | `engine::rebase` with one removal and two Forest patches, then `scorer::judge` with a deterministic in-test scorer: every cohort creature is a fixed point of both sorters; labels, checksums and applied ids are pinned exactly and scores to 1e-6 relative (see below) |
| `ockham_replay_with_each_sorter_is_identical` | `ockham::apply_with_sorter` with the legacy and the core sorter on identical inputs: mean ablation of `h1` and identity collapse of `h3` on the fleet champion, refusals (not hidden, non-finite mean) with identical errors, unknown uuids, and canonicalised 100- and 2000-synapse synthetic creatures with both strategies; full `Result`, `creature_to_json` bytes, weight and bias bits, added and removed uuids all equal |
| `engine_replay_and_verdict_with_each_sorter_are_identical` | `engine::rebase_with_sorter` with each sorter: equal `RebaseOutcome`s, candidate labels, applied ids, checksums and bytes; `scorer::judge` verdicts (baseline, ranking, winner, score and error bits) equal; the legacy arm still matches the recorded goldens; a 400-synapse synthetic cohort with four removals is equal too |
| `a_divergent_sorter_is_detected_by_the_replay_differential` | positive control: a sorter that reverses the canonical order passed to `engine::rebase_with_sorter` makes the Ockham enhancement `Incompatible` (`SORT_FAILURE`, `synapses not sorted`) while production reports it applied, so the seam provably reaches the replay |
| `cli_replay_matches_the_recorded_goldens_and_its_output_is_a_fixed_point` | the same through `cli::run_with` on a real corpus: candidates, verdict, emitted checksum, published creature |

The golden literals were recorded while the core v0.46.13 bump was in place
but `creature.rs` still had the old body, and passed unchanged after the swap.
Scores are compared to a relative tolerance of 1e-6, not exact bits: they go
through the platform's `f32` maths library, whose low bits differ between
operating systems and CPUs, while the exact checksums already prove that both
sorters produced identical creatures.
No worker counts exist on this path: the sorter, the engine and the in-test
scorer are single-threaded.

## Method

```bash
cargo run --release --example sort_bench -- --sizes 100,1000,10000,100000 --repeats 7 --seed 164 < /dev/null
```

Run twice in each state (four runs). "Before" is `creature.rs` temporarily
restored to the pre-change body (uncommitted), "after" is the forwarding
version. To reproduce "before" on this branch:

```bash
git checkout 45f34c4 -- rebase/src/creature.rs
cargo run --release --example sort_bench -- --sizes 100,1000,10000,100000 --repeats 7 --seed 164 < /dev/null
git checkout HEAD -- rebase/src/creature.rs
```

Checking out only `rebase/src/creature.rs` from 45f34c4 (the base branch head)
keeps this branch's core v0.46.13 pin in `rebase/Cargo.toml` and restores the
pre-change sorter body. `git diff 45f34c4 HEAD -- rebase/src/creature.rs`
touches only the sorter, its doc comment and the imports it no longer needs
(`HashMap`, `parse_synapse_type`).

| Arm | Measures |
| --- | --- |
| `sort/legacy` | the pre-change sorter from `legacy.rs`; the same code in both states, so it is the control for host variation |
| `sort/core` | whatever `neat_ai_rebase::creature::sort_synapses_canonically` is in that state: the pre-change body before, core's sorter after |
| `replay/production` | enclosing workload: one `ockham::apply` (mean-ablation removal of a hidden neuron, core cleanup, the production sort, `validate_creature`) on the same creature |

Synthetic creatures (`synthetic_creature` in `legacy.rs`; seeded xorshift, no
`rand`) have inputs, hidden neurons and trailing outputs and unique synapse
triples. Orders: `sorted`; `appended` (sorted base with about 7% unsorted tail,
as a graft or prune leaves it); `random` (seeded shuffle). The clone is made
outside the timed region; index construction is inside both sorts. Arm order
alternates by repeat. Allocations and peak bytes come from the example's
counting global allocator. Replay was run at every size, including 100,000
synapses (about 0.3 s each). Timings are indicative only: they were taken on a
shared, parallel host (load average about 6 on 7 vCPUs when started), and
nothing gates CI on them.

Host and toolchain:

```text
rustc 1.99.1 (58cf8f9c3 2026-10-13)
binary: rustc
commit-hash: 58cf8f9c35b355199727627d07ae34a4e2846d67
commit-date: 2026-10-13
host: aarch64-unknown-linux-gnu
release: 1.99.1
LLVM version: 23.1.1
cargo 1.99.1 (5f94df478 2026-08-27)
7
Architecture:                            aarch64
CPU op-mode(s):                          64-bit
Byte Order:                              Little Endian
CPU(s):                                  7
On-line CPU(s) list:                     0-6
Vendor ID:                               Apple
Model name:                              -
Model:                                   0
Thread(s) per core:                      1
Core(s) per cluster:                     7
Socket(s):                               -
Cluster(s):                              1
Stepping:                                0x0
BogoMIPS:                                48.00
Flags:                                   fp asimd aes pmull sha1 sha2 crc32 atomics fphp asimdhp cpuid asimdrdm jscvt fcma lrcpc dcpop sha3 asimddp sha512 asimdfhm dit uscat ilrcpc flagm sb dcpodp flagm2 frint i8mm bf16 afp rpres
NUMA node(s):                            1
NUMA node0 CPU(s):                       0-6
Vulnerability Gather data sampling:      Not affected
Vulnerability Ghostwrite:                Not affected
Vulnerability Indirect target selection: Not affected
 03:56:48 up 54 min,  0 users,  load average: 6.08, 3.06, 1.76
```

## Results

Median in microseconds per operation, with min-max over 7 repeats in
brackets. Allocations, bytes and peak are per operation and identical across
runs.

### `sort/legacy` (control: unchanged code in both states)

| Size | Order | before run 1 | before run 2 | after run 1 | after run 2 | Allocs/op before→after | Bytes/op before→after | Peak bytes before→after |
| ---: | --- | ---: | ---: | ---: | ---: | --- | --- | --- |
| 100 | appended | 19.0 (17.0–26.6) | 29.0 (20.7–35.2) | 17.1 (16.5–26.3) | 26.8 (17.6–36.4) | 30 → 30 | 10002 → 10002 | 10002 → 10002 |
| 100 | random | 90.7 (60.8–108.8) | 83.2 (60.1–110.6) | 76.8 (62.2–92.3) | 72.3 (67.4–90.7) | 30 → 30 | 10002 → 10002 | 10002 → 10002 |
| 100 | sorted | 13.9 (11.3–15.8) | 12.8 (9.8–16.2) | 11.7 (8.9–15.0) | 10.3 (7.9–14.3) | 30 → 30 | 10002 → 10002 | 10002 → 10002 |
| 1000 | appended | 266.5 (240.0–302.9) | 227.5 (201.7–297.7) | 210.8 (193.7–235.2) | 212.2 (180.3–307.3) | 83 → 83 | 92624 → 92624 | 92624 → 92624 |
| 1000 | random | 1,249.0 (1,123.7–1,520.7) | 1,161.0 (1,066.2–1,244.5) | 1,018.0 (931.8–1,490.3) | 1,124.1 (1,068.2–1,181.9) | 83 → 83 | 92624 → 92624 | 92624 → 92624 |
| 1000 | sorted | 101.8 (81.5–139.8) | 102.2 (80.4–132.1) | 91.6 (73.7–101.7) | 101.8 (86.5–126.3) | 83 → 83 | 92624 → 92624 | 92624 → 92624 |
| 10000 | appended | 2,657.0 (2,417.9–3,367.6) | 2,708.9 (2,383.6–3,682.4) | 2,534.6 (2,196.7–3,328.3) | 2,629.2 (2,001.6–3,768.9) | 265 → 265 | 898304 → 898304 | 898304 → 898304 |
| 10000 | random | 15,205.3 (14,098.3–20,479.1) | 15,569.0 (14,120.6–19,111.4) | 14,950.7 (13,585.0–16,149.3) | 16,111.4 (14,503.3–19,611.6) | 265 → 265 | 898304 → 898304 | 898304 → 898304 |
| 10000 | sorted | 998.3 (643.1–1,225.9) | 952.9 (706.0–1,445.1) | 987.1 (798.0–1,324.7) | 962.4 (785.5–1,160.6) | 265 → 265 | 898304 → 898304 | 898304 → 898304 |
| 100000 | appended | 29,563.0 (26,448.1–32,485.6) | 32,205.5 (27,008.6–37,999.4) | 29,828.6 (26,725.0–40,731.6) | 32,430.1 (29,808.1–41,546.2) | 832 → 832 | 8038459 → 8038459 | 8038459 → 8038459 |
| 100000 | random | 220,985.2 (205,507.9–292,711.2) | 223,699.5 (196,003.9–238,880.5) | 216,944.6 (196,456.1–237,768.4) | 228,810.1 (189,775.1–258,035.3) | 832 → 832 | 8038459 → 8038459 | 8038459 → 8038459 |
| 100000 | sorted | 9,384.6 (8,251.6–12,139.3) | 11,456.9 (8,275.0–13,476.4) | 8,636.2 (7,890.7–11,775.1) | 10,168.8 (7,918.9–16,109.9) | 832 → 832 | 8038459 → 8038459 | 8038459 → 8038459 |

### `sort/core` (production sorter: pre-change before, core after)

| Size | Order | before run 1 | before run 2 | after run 1 | after run 2 | Allocs/op before→after | Bytes/op before→after | Peak bytes before→after |
| ---: | --- | ---: | ---: | ---: | ---: | --- | --- | --- |
| 100 | appended | 22.6 (17.4–36.1) | 27.1 (20.8–29.3) | 8.9 (5.8–9.6) | 8.8 (6.3–11.8) | 30 → 2 | 10002 → 4008 | 10002 → 4008 |
| 100 | random | 94.3 (78.3–135.0) | 78.4 (74.4–86.3) | 6.5 (6.2–9.1) | 6.4 (6.1–9.2) | 30 → 2 | 10002 → 4008 | 10002 → 4008 |
| 100 | sorted | 9.2 (9.0–15.7) | 15.2 (9.6–22.3) | 5.5 (4.9–8.2) | 7.5 (4.9–7.9) | 30 → 2 | 10002 → 4008 | 10002 → 4008 |
| 1000 | appended | 250.9 (220.9–303.5) | 227.8 (201.9–322.1) | 72.8 (61.4–89.4) | 69.0 (64.2–84.5) | 83 → 2 | 92624 → 35208 | 92624 → 35208 |
| 1000 | random | 1,316.8 (1,191.7–2,111.7) | 1,175.2 (1,026.5–1,245.3) | 76.8 (64.8–116.7) | 86.7 (81.2–123.3) | 83 → 2 | 92624 → 35208 | 92624 → 35208 |
| 1000 | sorted | 94.2 (88.0–151.6) | 103.2 (84.0–142.2) | 59.4 (48.5–66.0) | 56.5 (43.4–69.5) | 83 → 2 | 92624 → 35208 | 92624 → 35208 |
| 10000 | appended | 2,824.1 (2,570.7–3,383.1) | 2,790.6 (2,555.7–3,621.1) | 996.5 (873.1–1,082.0) | 927.0 (796.0–1,437.7) | 265 → 2 | 898304 → 326408 | 898304 → 326408 |
| 10000 | random | 16,905.9 (15,873.3–18,498.4) | 15,415.4 (14,104.5–20,361.2) | 1,313.8 (968.3–1,791.5) | 1,442.9 (1,193.2–1,782.4) | 265 → 2 | 898304 → 326408 | 898304 → 326408 |
| 10000 | sorted | 872.0 (771.8–1,009.4) | 906.4 (642.7–1,747.6) | 629.4 (520.4–800.1) | 733.8 (462.6–1,029.0) | 265 → 2 | 898304 → 326408 | 898304 → 326408 |
| 100000 | appended | 31,017.6 (28,179.6–38,327.9) | 32,504.2 (27,432.6–33,100.5) | 11,003.4 (9,318.3–14,033.0) | 11,945.9 (10,181.9–14,315.8) | 832 → 2 | 8038459 → 3225608 | 8038459 → 3225608 |
| 100000 | random | 227,601.9 (209,884.8–259,858.7) | 223,156.6 (207,049.1–246,910.2) | 17,429.4 (12,768.4–21,340.2) | 16,334.8 (14,156.5–23,802.7) | 832 → 2 | 8038459 → 3225608 | 8038459 → 3225608 |
| 100000 | sorted | 9,410.2 (7,714.8–15,274.5) | 9,191.7 (7,037.3–11,215.5) | 4,934.9 (4,713.0–6,487.2) | 5,821.5 (5,172.8–7,094.8) | 832 → 2 | 8038459 → 3225608 | 8038459 → 3225608 |

### `replay/production` (`ockham::apply`, one removal)

| Size | Order | before run 1 | before run 2 | after run 1 | after run 2 | Allocs/op before→after | Bytes/op before→after | Peak bytes before→after |
| ---: | --- | ---: | ---: | ---: | ---: | --- | --- | --- |
| 100 | appended | 198.0 (122.8–362.6) | 194.9 (122.5–235.4) | 177.6 (114.2–218.2) | 159.3 (141.1–362.2) | 1332 → 1305 | 137910 → 132423 | 36715 → 36715 |
| 100 | random | 315.0 (244.2–1,632.8) | 199.4 (156.1–322.0) | 159.3 (115.4–274.5) | 160.0 (118.6–233.6) | 1332 → 1305 | 137910 → 132423 | 36715 → 36715 |
| 100 | sorted | 157.5 (115.1–377.5) | 210.6 (141.2–312.5) | 138.1 (103.0–154.3) | 149.6 (109.2–223.2) | 1332 → 1305 | 137910 → 132423 | 36715 → 36715 |
| 1000 | appended | 1,506.0 (1,149.0–2,244.5) | 1,711.8 (1,257.6–2,335.8) | 1,272.7 (1,023.2–1,446.5) | 1,189.2 (998.9–1,662.8) | 9538 → 9458 | 1317046 → 1260921 | 315477 → 315477 |
| 1000 | random | 2,590.9 (2,290.0–5,761.3) | 2,224.9 (1,934.4–2,491.5) | 1,214.4 (1,056.2–1,375.5) | 1,529.0 (1,270.2–1,928.9) | 9538 → 9458 | 1317046 → 1260921 | 315477 → 315477 |
| 1000 | sorted | 1,220.3 (1,025.7–1,818.6) | 1,537.7 (1,331.1–2,468.6) | 1,308.8 (1,103.8–1,587.3) | 1,201.9 (1,050.4–1,365.0) | 9538 → 9458 | 1317046 → 1260921 | 315477 → 315477 |
| 10000 | appended | 20,849.1 (13,102.0–25,943.8) | 20,954.0 (16,877.2–27,774.5) | 15,835.8 (12,981.3–20,459.1) | 16,980.1 (13,730.7–21,233.7) | 85400 → 85138 | 11035615 → 10467755 | 2977661 → 2977661 |
| 10000 | random | 29,350.6 (24,909.3–65,008.4) | 32,245.4 (26,795.9–37,884.2) | 17,316.1 (13,406.6–26,783.6) | 17,040.3 (13,511.7–24,930.2) | 85400 → 85138 | 11035615 → 10467755 | 2977661 → 2977661 |
| 10000 | sorted | 17,678.6 (16,196.0–19,282.8) | 15,766.5 (15,203.7–21,439.6) | 17,249.8 (16,657.5–21,448.7) | 18,845.0 (14,688.3–21,945.9) | 85400 → 85138 | 11035615 → 10467755 | 2977661 → 2977661 |
| 100000 | appended | 377,748.8 (315,402.4–481,938.8) | 353,156.8 (303,046.4–405,526.7) | 320,829.4 (269,695.9–379,620.4) | 352,516.2 (280,257.0–437,436.3) | 818915 → 818086 | 97185478 → 92362967 | 29529229 → 29529229 |
| 100000 | random | 494,714.7 (446,616.1–538,755.7) | 532,958.2 (472,859.3–595,561.9) | 303,249.2 (209,224.2–379,258.8) | 253,245.1 (229,006.3–310,498.2) | 818915 → 818086 | 97185478 → 92362967 | 29529229 → 29529229 |
| 100000 | sorted | 374,657.8 (319,102.7–430,471.5) | 359,927.7 (309,706.8–421,837.5) | 295,471.5 (259,461.5–328,465.7) | 321,526.2 (294,455.0–339,903.3) | 818915 → 818086 | 97185478 → 92362967 | 29529229 → 29529229 |

### Production sorter, after over before (median of `sort/core`, and of `replay/production`)

| Size | Order | Sort run 1 | Sort run 2 | Replay run 1 | Replay run 2 |
| ---: | --- | ---: | ---: | ---: | ---: |
| 100 | sorted | 0.598 | 0.492 | 0.877 | 0.710 |
| 100 | appended | 0.396 | 0.323 | 0.897 | 0.817 |
| 100 | random | 0.069 | 0.082 | 0.506 | 0.802 |
| 1000 | sorted | 0.630 | 0.548 | 1.073 | 0.782 |
| 1000 | appended | 0.290 | 0.303 | 0.845 | 0.695 |
| 1000 | random | 0.058 | 0.074 | 0.469 | 0.687 |
| 10000 | sorted | 0.722 | 0.810 | 0.976 | 1.195 |
| 10000 | appended | 0.353 | 0.332 | 0.760 | 0.810 |
| 10000 | random | 0.078 | 0.094 | 0.590 | 0.528 |
| 100000 | sorted | 0.524 | 0.633 | 0.789 | 0.893 |
| 100000 | appended | 0.355 | 0.368 | 0.849 | 0.998 |
| 100000 | random | 0.077 | 0.073 | 0.613 | 0.475 |

## Reading

- The sort alone is faster in all 24 size-and-order cells in both runs
  (ratios 0.058 to 0.810). The largest gain is on shuffled input (about 13x),
  because the legacy comparator did two hash lookups of owned strings per
  comparison. Already-sorted input gains the least (0.49 to 0.81).
- Allocations per sort drop from 30 / 83 / 265 / 832 (sizes 100 to 100,000) to
  2, and bytes by about 60% (8.0 MB to 3.2 MB at 100,000). Peak bytes fall by
  the same amount.
- `replay/production` allocates 0.1% to 2% less. Its time ratio is below 1 in
  22 of 24 cells and scatters from 0.47 to 1.20 (the two cells above 1 are
  sorted input), which is host noise for the sorted cases: the core sort is 2
  to 5% of a replay there (`core sort share` in the bench's stderr table; 2 to
  6% once the appended cells are included), and the unchanged `sort/legacy`
  control moves by 10 to 20% between runs. The shuffled cells (0.47 to 0.80)
  are a real gain, because the legacy sort was about half of the *before*
  replay at 100,000 (221 of 495 ms median in run 1).
- No cell shows a regression beyond that noise, so the core sorter is kept.

## Reproduce

```bash
cargo run --release --example sort_bench -- --sizes 100,1000,10000,100000 --repeats 7 --seed 164 < /dev/null
cargo test -p neat-ai-rebase -q --test canonical_sort_differential
```

`./quality.sh` runs the whole suite, which includes the differential test.
