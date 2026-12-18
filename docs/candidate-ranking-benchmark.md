# Candidate ranking benchmark (Issue #165)

## Decision

**Not retained; the current implementation is kept.** `build_verdict` in
`rebase/src/scorer.rs` is unchanged. It still sorts the scored candidates with
the stable `sort_by` (delta descending, label ascending) and takes the winner
from the first entry when `delta > min_improvement`. Nothing in production
changed. The experiment lives only in the `rank_bench` example and the
differential test.

An index-permutation ranker (`indexed_rank`) was equivalent in every test but
showed no reproducible benefit at representative cohort sizes.

## Why there is no winner-only path

Every production consumer needs the whole ordered list, so a winner-only linear
selection has no caller.

| Consumer | Use of the ordered list |
| --- | --- |
| `rebase/src/cli.rs` | appends the whole `Verdict` to the journal (`Record::Verdict`) and stores it in `rebase.json` (`summary.verdict`) |
| `Verdict::authoritative_best` (`scorer.rs`) | reads `candidates.first()` when there is no paired verification |
| `judge_cohort` | verifies `verdict.winner`, taken from the first entry |
| `rebase/src/report.rs` | reads the journalled `candidates` back (their best delta, when there is no paired verification) |

`--max-candidates` defaults to 8 (`DEFAULT_MAX_CANDIDATES` in `cli.rs`), so a
typical verdict ranks at most 8 candidates.

## What was tried

`indexed_rank` sorts a `Vec<usize>` of indices with `sort_unstable_by`, using
the same comparator plus an original-position tie break, then applies the
permutation once in place by cycle-following swaps. `size_of::<ScoredCandidate>()`
is 184 bytes on the benchmark host.

## Equivalence

`rebase/tests/verdict_ranking_differential.rs` runs in CI. It compares
production `judge`/`judge_cohort`, the verbatim pre-change copies
(`legacy_rank` inside `build_verdict_ranked`, and `judge_cohort_ranked` for the
verification path) and `indexed_rank` on identical fixed scorer
outputs (the `scripted` backend; this path has no worker count). It requires
equal `Verdict`, equal serialised JSON and equal f64 bit patterns.

| Test | Covers |
| --- | --- |
| `empty_cohort_has_no_candidates_and_no_winner` | empty cohort |
| `singleton_winning_candidate_is_the_winner` | one candidate, wins |
| `singleton_losing_candidate_gives_no_winner` | one candidate, loses |
| `tied_scores_order_by_label_ascending` | ties broken by label |
| `threshold_equality_is_not_a_win_but_just_below_is` | `delta == min_improvement` |
| `missing_baseline_result_is_an_error_in_every_arm` | missing baseline |
| `missing_candidate_result_names_the_first_in_cohort_order` | missing candidate |
| `provisional_cohort_winner_rejected_on_verification` | production `judge_cohort` against the pre-change copy (`judge_cohort_ranked`) with legacy and indexed ranking: complete verdicts including the verification (label, confirmed, delta, baseline and result bits) are identical; winner withdrawn, delta 0 |
| `provisional_cohort_winner_confirmed_on_verification` | the same three arms when the full pass confirms: winner kept, delta 0.25 |
| `indexed_rank_breaks_full_ties_by_original_position` | entries tied on both delta and label keep their original order under `legacy_rank` and `indexed_rank` |
| `seeded_sweep_all_arms_agree` | seeds 0-19, sizes 0, 1, 2, 3, 8, 9, 64, 257, no ties and 2 or 7 tied levels (production only for sizes up to 64) |

## Method

```bash
cargo run --release --example rank_bench -- --sizes 8,64,512,4096 --repeats 7 --seed 165
cargo run --release --example rank_bench -- --sizes 8,64,512,4096 --repeats 7 --seed 683 --ties 3
```

| Arm | Measures |
| --- | --- |
| `rank/legacy`, `rank/indexed` | the affected operation alone |
| `verdict/legacy`, `verdict/indexed` | complete verdict construction from a fixed results map |
| `judge/production` | enclosing workload: production `judge` with a scripted scorer, staging files to a temp dir; it runs the legacy ranking |

Allocation count, bytes and peak live bytes come from the example's counting
global allocator. Arm order alternates by repeat. Timings are indicative only
(shared, parallel host) and nothing gates CI on them.

Host: Linux 6.18.15 aarch64 guest (CPU implementer 0x61, Apple silicon), 7
vCPUs, 15 GiB RAM, shared with other jobs. Toolchain rustc 1.99.1 / cargo
1.99.1 (`rust-toolchain.toml` channel 1.99.0), release profile, 2026-12-18.

## Results

### Run 1 (seed 165, continuous scores)

| Size | Arm | Median ns | Min ns | Max ns | Mean ± sd ns | Allocs/op | Bytes/op | Peak bytes |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 8 | rank/legacy | 418 | 376 | 812 | 470±140 | 0.0 | 0 | 0 |
| 8 | rank/indexed | 413 | 352 | 535 | 447±75 | 1.0 | 64 | 64 |
| 8 | verdict/legacy | 3257 | 2719 | 3758 | 3232±342 | 83 | 4979 | 4979 |
| 8 | verdict/indexed | 3069 | 2742 | 3812 | 3137±373 | 84 | 5043 | 4979 |
| 8 | judge/production | 688242 | 258831 | 784023 | 596023±207392 | 204 | 12479 | 6590 |
| 64 | rank/legacy | 3485 | 2848 | 4224 | 3385±465 | 1.0 | 11776 | 11776 |
| 64 | rank/indexed | 2765 | 2225 | 4106 | 2937±692 | 1.0 | 512 | 512 |
| 64 | verdict/legacy | 111490 | 34586 | 138335 | 86469±42624 | 737 | 64379 | 64027 |
| 64 | verdict/indexed | 35541 | 33150 | 42654 | 36921±3737 | 737 | 53115 | 52763 |
| 64 | judge/production | 1444859 | 1252367 | 1580948 | 1442686±126404 | 1593 | 118959 | 76878 |
| 512 | rank/legacy | 50087 | 38098 | 72424 | 50240±10347 | 1.0 | 94208 | 94208 |
| 512 | rank/indexed | 28244 | 21073 | 35533 | 27330±5537 | 1.0 | 4096 | 4096 |
| 512 | verdict/legacy | 437314 | 326289 | 489204 | 414827±51538 | 5976 | 530971 | 529915 |
| 512 | verdict/indexed | 396324 | 304427 | 447579 | 379728±49423 | 5976 | 440859 | 439803 |
| 512 | judge/production | 6233875 | 4586250 | 9818042 | 6367159±1606634 | 12716 | 967791 | 638286 |
| 4096 | rank/legacy | 580672 | 508370 | 836492 | 625821±107250 | 1.0 | 753664 | 753664 |
| 4096 | rank/indexed | 409870 | 269523 | 527628 | 396385±97692 | 1.0 | 32768 | 32768 |
| 4096 | verdict/legacy | 4761875 | 3456104 | 10724333 | 5482098±2260643 | 47187 | 4203867 | 4203339 |
| 4096 | verdict/indexed | 5064479 | 4257760 | 6316666 | 5292845±680053 | 47187 | 3482971 | 3482443 |
| 4096 | judge/production | 51835667 | 46971903 | 103196208 | 66107788±21460023 | 101001 | 7701551 | 5078814 |

### Run 2 (seed 683, `--ties 3`)

| Size | Arm | Median ns | Min ns | Max ns | Allocs/op | Bytes/op | Peak bytes |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 8 | rank/legacy | 523 | 500 | 697 | 0 | 0 | 0 |
| 8 | rank/indexed | 771 | 515 | 858 | 1 | 64 | 64 |
| 8 | verdict/legacy | 4225 | 3610 | 4694 | 112 | 7531 | 7531 |
| 8 | verdict/indexed | 4419 | 3691 | 4744 | 113 | 7595 | 7531 |
| 8 | judge/production | 567510 | 130407 | 805815 | 233 | 15031 | 9142 |
| 64 | rank/legacy | 5998 | 5487 | 9766 | 1 | 11776 | 11776 |
| 64 | rank/indexed | 7339 | 4684 | 8452 | 1 | 512 | 512 |
| 64 | verdict/legacy | 101953 | 34671 | 132901 | 747 | 65259 | 64643 |
| 64 | verdict/indexed | 38173 | 33577 | 51970 | 747 | 53995 | 53483 |
| 64 | judge/production | 1378828 | 1126846 | 1461339 | 1604 | 121263 | 78918 |
| 512 | rank/legacy | 63872 | 62647 | 97619 | 1 | 94208 | 94208 |
| 512 | rank/indexed | 69810 | 41809 | 90855 | 1 | 4096 | 4096 |
| 512 | verdict/legacy | 476096 | 343303 | 491184 | 5853 | 520147 | 519619 |
| 512 | verdict/indexed | 365591 | 320639 | 517312 | 5853 | 430035 | 429507 |
| 512 | judge/production | 7431708 | 5614153 | 8527083 | 12591 | 954119 | 625142 |
| 4096 | rank/legacy | 765589 | 720318 | 1246615 | 1 | 753664 | 753664 |
| 4096 | rank/indexed | 471224 | 451771 | 808909 | 1 | 32768 | 32768 |
| 4096 | verdict/legacy | 5176729 | 3404948 | 6783052 | 47273 | 4211435 | 4210203 |
| 4096 | verdict/indexed | 3923260 | 3115562 | 6184365 | 47273 | 3490539 | 3489307 |
| 4096 | judge/production | 54412680 | 49845514 | 84910181 | 101078 | 7696207 | 5072766 |

### Ratios

Indexed over legacy median time; rank share of `judge` is the legacy rank
median over the `judge/production` median.

| Run | Size | rank | verdict | Rank share of judge |
| --- | ---: | ---: | ---: | ---: |
| 1 | 8 | 0.987 | 0.942 | 0.06% |
| 1 | 64 | 0.793 | 0.319 | 0.24% |
| 1 | 512 | 0.564 | 0.906 | 0.80% |
| 1 | 4096 | 0.706 | 1.064 | 1.12% |
| 2 | 8 | 1.476 | 1.046 | 0.09% |
| 2 | 64 | 1.224 | 0.374 | 0.44% |
| 2 | 512 | 1.093 | 0.768 | 0.86% |
| 2 | 4096 | 0.616 | 0.758 | 1.41% |

## Reading

- At the default cohort size (8) the index ranker is no faster (0.99x in one
  run, 1.48x slower in the other). It adds one 64-byte allocation where the
  stable sort used none, because its scratch fits on the stack.
- Ranking is under 0.1% of the scripted `judge` call at size 8. The real
  scorer's corpus pass (seconds, see
  [`cohort-scoring-experiment.md`](cohort-scoring-experiment.md)) is not even
  in that denominator.
- The index ranker's gain on the ranking alone is consistent only at 4096
  candidates (0.62-0.71x). It is mixed at 64 and 512: faster with continuous
  scores, slower with three tied levels.
- Its clear win is the sort's scratch memory: about 8 bytes per candidate
  instead of 184 (32 KiB against 736 KiB at 4096). The benchmark does not
  measure the rest of a candidate's footprint, and each candidate also carries
  a whole creature, so no share of total memory is claimed.
- The `verdict/*` median ratio at 64 (0.32 and 0.37) is not a ranking result.
  The gap (about 100 µs legacy against about 37 µs indexed median) is far
  larger than the whole ranking cost (about 3-6 µs), and it reproduced in both
  runs, so it is not one-off host noise. It is an arm-order artefact. The
  alternation in `main.rs` is per repeat: even repeats run `rank/*` first and
  then `verdict/legacy` straight after the `rank/*` batches free their cloned
  batches, and odd repeats run the arms in reverse, so `verdict/legacy` runs
  second. Per-repeat legacy / indexed ns per op at size 64:

  | Run | Even repeats (`verdict/legacy` first) | Odd repeats (`verdict/legacy` second) |
  | --- | --- | --- |
  | 1 (seed 165) | 128306/36786, 138335/33751, 111490/42464, 112225/33150 | 42248/42654, 34586/35541, 38090/34100 |
  | 2 (seed 683, ties 3) | 132901/37137, 130819/43130, 101953/33577, 117081/33764 | 34671/43077, 44503/38173, 49142/51970 |

  The slow legacy samples occur only when that arm runs first after the rank
  batches. In the odd repeats, where the two arms hold the other order, they
  agree within each run's spread (odd-repeat medians, legacy against indexed:
  38.1 against 35.5 µs in run 1; 44.5 against 43.1 µs in run 2).

No reproducible benefit on representative workloads, so per the issue the
existing implementation stays.

## Reproduce

```bash
cargo run --release --example rank_bench -- --sizes 8,64,512,4096 --repeats 7 --seed 165 < /dev/null
cargo run --release --example rank_bench -- --sizes 8,64,512,4096 --repeats 7 --seed 683 --ties 3 < /dev/null
cargo test -p neat-ai-rebase -q --test verdict_ranking_differential
```

`./quality.sh` runs the whole existing suite (`cargo test --workspace
--all-features -q`), which includes the differential test.

## Revisit when

Cohorts routinely exceed several thousand candidates (a raised
`--max-candidates`) and peak memory or ranking time shows up in a profile.
