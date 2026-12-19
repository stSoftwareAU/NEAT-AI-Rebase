//! Benchmark for issue #164: the canonical synapse sorter, before and after
//! forwarding to NEAT-AI-core's `sort_synapses_canonically`.
//!
//! ```text
//! cargo run --release --example sort_bench -- \
//!     [--sizes 100,1000,10000,100000] [--repeats 7] [--seed 164] \
//!     [--max-replay 100000]
//! ```
//!
//! For each synapse count and layout (`sorted`, `appended`, `random`) it
//! times the pre-change sorter (`sort/legacy`, kept in `legacy.rs`) against
//! the production sorter (`sort/core`, whichever implementation
//! `neat_ai_rebase::creature::sort_synapses_canonically` currently is), with
//! the clone outside the timed region and index construction inside both. The
//! enclosing workload is `replay/production`: one complete `ockham::apply`
//! (mean-ablation removal of a hidden neuron, core cleanup, the production
//! sort and `validate_creature`) on the same creature. `--max-replay` caps the
//! creature size the replay is run at.
//!
//! One JSON line per (size, order, repeat, arm) and one summary line per
//! (size, order, arm) go to stdout; an aligned table goes to stderr. Timings
//! are indicative only and never gate CI.

mod legacy;

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::BTreeMap;
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use legacy::{Order, legacy_sort_synapses_canonically, synthetic_creature};
use neat_ai_rebase::Application;
use neat_ai_rebase::creature::sort_synapses_canonically;
use neat_ai_rebase::enhancement::{OckhamRemoval, RemovalStrategy};
use neat_ai_rebase::ockham;
use neat_core::{CreatureExport, creature_to_json};
use serde_json::json;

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

const ARMS: [&str; 3] = ["sort/legacy", "sort/core", "replay/production"];

struct Args {
    sizes: Vec<usize>,
    repeats: usize,
    seed: u64,
    max_replay: usize,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        sizes: vec![100, 1000, 10_000, 100_000],
        repeats: 7,
        seed: 164,
        max_replay: 100_000,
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
            "--max-replay" => {
                a.max_replay = value()?.parse().map_err(|e| format!("--max-replay: {e}"))?;
            }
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

fn replay(creature: &CreatureExport, victim: &str) -> bool {
    let removal = OckhamRemoval {
        neuron_uuid: victim.to_string(),
        strategy: RemovalStrategy::MeanAblation { mean: 0.0 },
    };
    matches!(
        black_box(ockham::apply(&removal, black_box(creature))),
        Ok(Application::Applied { .. })
    )
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = parse_args()?;
    // (size, order, arm) -> samples
    let mut all: BTreeMap<(usize, usize, usize), Vec<Sample>> = BTreeMap::new();

    for &n in &args.sizes {
        for (oi, order) in Order::ALL.into_iter().enumerate() {
            let creature = synthetic_creature(n, order, args.seed);
            let mut a = creature.clone();
            let mut b = creature.clone();
            legacy_sort_synapses_canonically(&mut a);
            sort_synapses_canonically(&mut b);
            assert_eq!(
                creature_to_json(&a)?,
                creature_to_json(&b)?,
                "sorters differ at n={n} {order:?}"
            );
            let victim = format!("h{}", (2 * (n as f64).sqrt() as usize).max(4) / 2);
            let do_replay = n <= args.max_replay;
            if do_replay && !replay(&creature, &victim) {
                return Err(format!("replay of {victim} did not apply at n={n} {order:?}").into());
            }
            let batch = (400_000 / n).clamp(1, 256);
            let replay_iters = (20_000 / n).clamp(1, 16);

            for r in 0..args.repeats {
                let mut arms = vec![0usize, 1];
                if do_replay {
                    arms.push(2);
                }
                if r % 2 == 1 {
                    arms.reverse();
                }
                for arm in arms {
                    let sample = match arm {
                        0 | 1 => {
                            let mut clones: Vec<CreatureExport> =
                                (0..batch).map(|_| creature.clone()).collect();
                            let s = measure(batch, || {
                                for c in &mut clones {
                                    if arm == 0 {
                                        legacy_sort_synapses_canonically(c);
                                    } else {
                                        sort_synapses_canonically(c);
                                    }
                                }
                                black_box(&clones);
                            });
                            drop(clones);
                            s
                        }
                        _ => measure(replay_iters, || {
                            for _ in 0..replay_iters {
                                black_box(replay(&creature, &victim));
                            }
                        }),
                    };
                    println!(
                        "{}",
                        json!({"size": n, "order": order.label(), "repeat": r, "arm": ARMS[arm],
                            "ns_per_op": sample.ns, "allocs_per_op": sample.allocs,
                            "bytes_per_op": sample.bytes, "peak_bytes": sample.peak})
                    );
                    all.entry((n, oi, arm)).or_default().push(sample);
                }
            }
        }
    }

    let mut medians: BTreeMap<(usize, usize, usize), f64> = BTreeMap::new();
    eprintln!(
        "{:>7} {:<9} {:<18} {:>13} {:>13} {:>13} {:>10} {:>12} {:>12}",
        "size",
        "order",
        "arm",
        "median_ns",
        "min_ns",
        "max_ns",
        "allocs/op",
        "bytes/op",
        "peak_bytes"
    );
    for (&(n, oi, arm), samples) in &all {
        let ns: Vec<f64> = samples.iter().map(|s| s.ns).collect();
        let med = median(&ns);
        let min = ns.iter().copied().fold(f64::INFINITY, f64::min);
        let max = ns.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let mean = ns.iter().sum::<f64>() / ns.len() as f64;
        let sd = (ns.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / ns.len() as f64).sqrt();
        let last = samples[samples.len() - 1];
        medians.insert((n, oi, arm), med);
        let order = Order::ALL[oi].label();
        println!(
            "{}",
            json!({"summary": {"size": n, "order": order, "arm": ARMS[arm], "median_ns": med,
                "min_ns": min, "max_ns": max, "mean_ns": mean, "stddev_ns": sd,
                "allocs_per_op": last.allocs, "bytes_per_op": last.bytes,
                "peak_bytes": last.peak}})
        );
        eprintln!(
            "{n:>7} {order:<9} {:<18} {med:>13.0} {min:>13.0} {max:>13.0} {:>10.1} {:>12.0} {:>12.0}",
            ARMS[arm], last.allocs, last.bytes, last.peak
        );
    }
    eprintln!();
    eprintln!(
        "{:>7} {:<9} {:>16} {:>22}",
        "size", "order", "core/legacy sort", "core sort share of replay"
    );
    for &n in &args.sizes {
        for (oi, order) in Order::ALL.into_iter().enumerate() {
            let m = |arm: usize| medians.get(&(n, oi, arm)).copied();
            let share = m(2)
                .map(|r| format!("{:.2}%", 100.0 * m(1).unwrap_or(0.0) / r))
                .unwrap_or_else(|| "-".into());
            eprintln!(
                "{n:>7} {:<9} {:>16.3} {share:>22}",
                order.label(),
                m(1).unwrap_or(0.0) / m(0).unwrap_or(1.0)
            );
        }
    }
    Ok(())
}
