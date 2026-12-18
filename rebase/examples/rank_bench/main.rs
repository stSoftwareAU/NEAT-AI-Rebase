//! Benchmark for issue #165: candidate ranking inside verdict construction.
//!
//! ```text
//! cargo run --release --example rank_bench -- \
//!     [--sizes 8,64,512,4096] [--repeats 7] [--seed 165] [--ties K]
//! ```
//!
//! For each cohort size it compares the pre-change ranking (`legacy`) with
//! the index-permutation ranker (`indexed`) on three scopes: the ranking
//! alone (`rank/*`), complete verdict construction from a fixed results map
//! (`verdict/*`), and the enclosing production `judge` call with a scripted
//! scorer (`judge/production`, which is the legacy code). `--ties K`
//! quantises scores to K levels so many tie exactly.
//!
//! One JSON line per (size, repeat, arm) and one summary line per (size, arm)
//! go to stdout; an aligned table goes to stderr. Timings are indicative only
//! and never gate CI.

mod ranking;

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::BTreeMap;
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use neat_ai_rebase::scorer::{ScoredCandidate, ScorerMode, judge};
use serde_json::json;

use ranking::{
    build_verdict_ranked, indexed_rank, legacy_rank, scripted_for, synthetic_outcome,
    synthetic_results,
};

struct Counting;

static ALLOCS: AtomicUsize = AtomicUsize::new(0);
static BYTES: AtomicUsize = AtomicUsize::new(0);
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn grow(n: usize) {
    ALLOCS.fetch_add(1, Relaxed);
    BYTES.fetch_add(n, Relaxed);
    let live = LIVE.fetch_add(n, Relaxed) + n;
    PEAK.fetch_max(live, Relaxed);
}

// SAFETY: every call is forwarded unchanged to `System`; only counters change.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        grow(l.size());
        unsafe { System.alloc(l) }
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        grow(l.size());
        unsafe { System.alloc_zeroed(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size(), Relaxed);
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        ALLOCS.fetch_add(1, Relaxed);
        if new >= l.size() {
            BYTES.fetch_add(new - l.size(), Relaxed);
            let live = LIVE.fetch_add(new - l.size(), Relaxed) + new - l.size();
            PEAK.fetch_max(live, Relaxed);
        } else {
            LIVE.fetch_sub(l.size() - new, Relaxed);
        }
        unsafe { System.realloc(p, l, new) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// Zero the counters and set the peak to the current live size.
fn reset_counters() {
    ALLOCS.store(0, Relaxed);
    BYTES.store(0, Relaxed);
    PEAK.store(LIVE.load(Relaxed), Relaxed);
}

#[derive(Clone, Copy)]
struct Sample {
    ns: f64,
    allocs: f64,
    bytes: f64,
    peak: f64,
}

/// Run `f` once, which performs `ops` operations, and report per-op figures.
fn measure(ops: usize, f: impl FnOnce()) -> Sample {
    let start_live = LIVE.load(Relaxed);
    reset_counters();
    let t = Instant::now();
    f();
    let ns = t.elapsed().as_nanos() as f64;
    let (a, b) = (ALLOCS.load(Relaxed), BYTES.load(Relaxed));
    let peak = PEAK.load(Relaxed).saturating_sub(start_live);
    let o = ops as f64;
    Sample {
        ns: ns / o,
        allocs: a as f64 / o,
        bytes: b as f64 / o,
        peak: peak as f64,
    }
}

const ARMS: [&str; 5] = [
    "rank/legacy",
    "rank/indexed",
    "verdict/legacy",
    "verdict/indexed",
    "judge/production",
];

struct Args {
    sizes: Vec<usize>,
    repeats: usize,
    seed: u64,
    ties: Option<u32>,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        sizes: vec![8, 64, 512, 4096],
        repeats: 7,
        seed: 165,
        ties: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let mut value = || it.next().ok_or_else(|| format!("{flag} needs a value"));
        match flag.as_str() {
            "--sizes" => {
                a.sizes = value()?
                    .split(',')
                    .map(|s| s.trim().parse().map_err(|e| format!("bad size {s:?}: {e}")))
                    .collect::<Result<_, _>>()?;
            }
            "--repeats" => a.repeats = value()?.parse().map_err(|e| format!("--repeats: {e}"))?,
            "--seed" => a.seed = value()?.parse().map_err(|e| format!("--seed: {e}"))?,
            "--ties" => a.ties = Some(value()?.parse().map_err(|e| format!("--ties: {e}"))?),
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    if a.sizes.is_empty() || a.sizes.contains(&0) {
        return Err("--sizes must be non-empty and positive".into());
    }
    if a.repeats == 0 {
        return Err("--repeats must be at least 1".into());
    }
    Ok(a)
}

fn median(v: &[f64]) -> f64 {
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    let n = s.len();
    if n % 2 == 1 {
        s[n / 2]
    } else {
        (s[n / 2 - 1] + s[n / 2]) / 2.0
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = parse_args()?;
    eprintln!(
        "size_of::<ScoredCandidate>() = {} bytes",
        std::mem::size_of::<ScoredCandidate>()
    );
    // (size, arm index) -> samples
    let mut all: BTreeMap<(usize, usize), Vec<Sample>> = BTreeMap::new();

    for &n in &args.sizes {
        let outcome = synthetic_outcome(n, args.seed);
        let results = synthetic_results(&outcome, args.seed, args.ties);
        let scorer = scripted_for(&results);
        let mode = ScorerMode::Full;
        let min = 1e-9;

        let verdict = |rank: fn(&mut Vec<ScoredCandidate>)| {
            build_verdict_ranked(&scorer, &outcome, &results, min, mode, rank)
        };
        let legacy = |v: &mut Vec<ScoredCandidate>| legacy_rank(v);
        let a = verdict(legacy)?;
        let b = verdict(|v| indexed_rank(v))?;
        assert_eq!(a, b, "legacy and indexed verdicts differ at n={n}");
        let unsorted =
            build_verdict_ranked(&scorer, &outcome, &results, min, mode, |_| {})?.candidates;

        let rank_batch = (1usize << 16) / n;
        let rank_batch = rank_batch.max(1);
        let verdict_iters = ((1usize << 14) / n).max(1);
        let judge_iters = (1024 / n).max(3);
        let tmp = tempfile::tempdir()?;
        let staging = tmp.path().join("staging");

        for r in 0..args.repeats {
            let mut order = [0usize, 1, 2, 3, 4];
            if r % 2 == 1 {
                order.reverse();
            }
            for arm in order {
                let sample = match arm {
                    0 | 1 => {
                        let mut batch: Vec<Vec<ScoredCandidate>> =
                            (0..rank_batch).map(|_| unsorted.clone()).collect();
                        let s = measure(rank_batch, || {
                            for v in &mut batch {
                                if arm == 0 {
                                    legacy_rank(v);
                                } else {
                                    indexed_rank(v);
                                }
                            }
                            black_box(&batch);
                        });
                        drop(batch);
                        s
                    }
                    2 | 3 => measure(verdict_iters, || {
                        for _ in 0..verdict_iters {
                            let v = if arm == 2 {
                                build_verdict_ranked(&scorer, &outcome, &results, min, mode, legacy)
                            } else {
                                build_verdict_ranked(&scorer, &outcome, &results, min, mode, |v| {
                                    indexed_rank(v)
                                })
                            };
                            black_box(v.ok());
                        }
                    }),
                    // Production `build_verdict` is the legacy code, so this
                    // is the enclosing workload for both rankers.
                    _ => measure(judge_iters, || {
                        for _ in 0..judge_iters {
                            let v = judge(&scorer, &outcome, tmp.path(), &staging, min, mode);
                            black_box(v.ok());
                        }
                    }),
                };
                println!(
                    "{}",
                    json!({"size": n, "repeat": r, "arm": ARMS[arm], "ns_per_op": sample.ns,
                        "allocs_per_op": sample.allocs, "bytes_per_op": sample.bytes,
                        "peak_bytes": sample.peak})
                );
                all.entry((n, arm)).or_default().push(sample);
            }
        }
    }

    let mut medians: BTreeMap<(usize, usize), f64> = BTreeMap::new();
    eprintln!(
        "{:>6} {:<17} {:>12} {:>12} {:>12} {:>10} {:>12} {:>12}",
        "size", "arm", "median_ns", "min_ns", "max_ns", "allocs/op", "bytes/op", "peak_bytes"
    );
    for (&(n, arm), samples) in &all {
        let ns: Vec<f64> = samples.iter().map(|s| s.ns).collect();
        let med = median(&ns);
        let min = ns.iter().copied().fold(f64::INFINITY, f64::min);
        let max = ns.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let mean = ns.iter().sum::<f64>() / ns.len() as f64;
        let sd = (ns.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / ns.len() as f64).sqrt();
        let last = samples[samples.len() - 1];
        medians.insert((n, arm), med);
        println!(
            "{}",
            json!({"summary": {"size": n, "arm": ARMS[arm], "median_ns": med, "min_ns": min,
                "max_ns": max, "mean_ns": mean, "stddev_ns": sd, "allocs_per_op": last.allocs,
                "bytes_per_op": last.bytes, "peak_bytes": last.peak}})
        );
        eprintln!(
            "{n:>6} {:<17} {med:>12.0} {min:>12.0} {max:>12.0} {:>10.1} {:>12.0} {:>12.0}",
            ARMS[arm], last.allocs, last.bytes, last.peak
        );
    }
    eprintln!();
    eprintln!(
        "{:>6} {:>18} {:>20} {:>22}",
        "size", "rank idx/legacy", "verdict idx/legacy", "rank share of judge"
    );
    for &n in &args.sizes {
        let m = |arm: usize| medians[&(n, arm)];
        eprintln!(
            "{n:>6} {:>18.3} {:>20.3} {:>21.2}%",
            m(1) / m(0),
            m(3) / m(2),
            100.0 * m(0) / m(4)
        );
    }
    Ok(())
}
