//! Benchmark: NEAT-AI-scorer's default directory mode against its `--cohort`
//! mode (scorer Issue #683) on real Rebase cohorts (Issue #154).
//!
//! ```text
//! cargo run --release --example cohort_bench -- \
//!     --scorer <rust_scorer> --out <dir> \
//!     [--shape small|production] [--records N] [--repeats R] [--seed S]
//! ```
//!
//! Defaults: shape `production`, records 20000 (`production`) or 50000
//! (`small`), repeats 5, seed 154.
//!
//! It builds a deterministic, public, generic layered champion, writes a
//! synthetic training corpus, builds four Rebase cohorts from seeded
//! enhancements and stages each one. For every cohort and repeat it times the
//! scorer in directory mode and in `--cohort` mode (alternating which runs
//! first so cache warmth does not favour one arm), then re-scores the cohort
//! winner alone in directory mode, because a cohort pass is a screen and the
//! fleet would pay for that confirmation too.
//!
//! What it measures per repeat: wall time of each arm, whether the scorer
//! reported that it hosted the cohort or fell back, score and ordering parity
//! between the two modes, whether the verification pass agrees, and winner
//! delta per second for each route. A separate arm adds `--cost MAE` to both
//! runs; cohort mode hosts only MSE/RMSE, so that arm must fall back.
//!
//! One JSON object per repeat goes to stdout and `<out>/cohort-bench.jsonl`,
//! followed by one `{"summary": ...}` line per configuration.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use neat_ai_rebase::creature::{creature_checksum, validate_source_creature};
use neat_ai_rebase::engine::{
    BASELINE_LABEL, EnhancementOutcome, RebaseOutcome, RebaseRequest, rebase,
};
use neat_ai_rebase::enhancement::{
    Enhancement, OckhamRemoval, Payload, ProducerContext, RemovalStrategy,
};
use neat_ai_rebase::fixtures::{creature, neuron, synapse};
use neat_ai_rebase::patch::{Node, Patch, Provenance};
use neat_ai_rebase::scorer::{ScoreResult, stage};
use neat_cli::scorer::parse_scorer_output;
use neat_core::CreatureExport;
use neat_core::corpus::corpus_info;
use neat_core::training_data::TrainingDataConfig;
use serde_json::{Value, json};

type Res<T> = Result<T, Box<dyn std::error::Error>>;
type Results = BTreeMap<String, ScoreResult>;

/// A candidate must beat the baseline by more than this to be a winner.
const MIN_IMPROVEMENT: f64 = 1e-9;
/// Score agreement required between the verification and cohort passes.
const VERIFY_REL_TOL: f64 = 1e-6;

#[derive(Clone, Copy, PartialEq)]
enum Shape {
    Small,
    Production,
}

impl Shape {
    fn name(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Production => "production",
        }
    }
}

struct Args {
    scorer: PathBuf,
    out: PathBuf,
    shape: Shape,
    records: usize,
    repeats: usize,
    seed: u64,
}

fn parse_args() -> Args {
    let mut scorer = None;
    let mut out = None;
    let mut shape = Shape::Production;
    let mut records = None;
    let mut repeats = 5usize;
    let mut seed = 154u64;
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let bad = |msg: String| -> ! {
        eprintln!("{msg}");
        std::process::exit(2);
    };
    let mut i = 0;
    while i < argv.len() {
        let flag = argv[i].clone();
        let value = argv.get(i + 1).cloned().unwrap_or_default();
        match flag.as_str() {
            "--scorer" => scorer = Some(PathBuf::from(value)),
            "--out" => out = Some(PathBuf::from(value)),
            "--shape" => {
                shape = match value.as_str() {
                    "small" => Shape::Small,
                    "production" => Shape::Production,
                    other => bad(format!("unknown shape `{other}` (small|production)")),
                }
            }
            "--records" => {
                records = Some(
                    value
                        .parse::<usize>()
                        .unwrap_or_else(|_| bad(format!("bad --records `{value}`"))),
                )
            }
            "--repeats" => {
                repeats = value
                    .parse()
                    .unwrap_or_else(|_| bad(format!("bad --repeats `{value}`")))
            }
            "--seed" => {
                seed = value
                    .parse()
                    .unwrap_or_else(|_| bad(format!("bad --seed `{value}`")))
            }
            other => bad(format!("unknown argument `{other}`")),
        }
        i += 2;
    }
    let records = records.unwrap_or(match shape {
        Shape::Production => 20_000,
        Shape::Small => 50_000,
    });
    if repeats == 0 || records < 4 {
        bad("--repeats must be >= 1 and --records >= 4".into());
    }
    Args {
        scorer: scorer.unwrap_or_else(|| bad("missing required argument --scorer".into())),
        out: out.unwrap_or_else(|| bad("missing required argument --out".into())),
        shape,
        records,
        repeats,
        seed,
    }
}

/// SplitMix64.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `[0, 1)`.
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Uniform in `[lo, hi)`.
    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.unit()
    }

    /// Uniform in `[0, n)`.
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

struct ShapeSpec {
    inputs: usize,
    layers: Vec<(usize, usize)>,
    squashes: Vec<&'static str>,
    anchor_extra: usize,
}

fn spec(shape: Shape) -> ShapeSpec {
    match shape {
        Shape::Production => ShapeSpec {
            inputs: 2511,
            layers: vec![(6000, 7), (1500, 12), (300, 13)],
            squashes: vec!["TANH", "LOGISTIC", "RELU", "IDENTITY", "GELU", "TANH"],
            anchor_extra: 1487,
        },
        Shape::Small => ShapeSpec {
            inputs: 12,
            layers: vec![(16, 4), (8, 5), (4, 6)],
            squashes: vec!["TANH", "LOGISTIC", "RELU", "IDENTITY", "GELU"],
            anchor_extra: 2,
        },
    }
}

const OUTPUTS: usize = 1;

/// Deterministic layered forward-only champion. Every neuron of a layer feeds
/// at least one neuron of the next, and the last layer's first neuron carries
/// extra fan-in, as a graft anchor does.
fn build_champion(spec: &ShapeSpec, seed: u64) -> Res<CreatureExport> {
    let mut rng = Rng(seed ^ 0xC0FF_EE00);
    let mut neurons = Vec::new();
    let mut synapses = Vec::new();
    let mut pool_size = spec.inputs;
    let pool_name = |layer: usize, i: usize| -> String {
        if layer == 0 {
            format!("input-{i}")
        } else {
            format!("h{}-{i}", layer - 1)
        }
    };
    let mut squash_index = 0usize;
    let last = spec.layers.len() - 1;
    for (l, &(width, fan)) in spec.layers.iter().enumerate() {
        for i in 0..width {
            let extra = if l == last && i == 0 {
                spec.anchor_extra
            } else {
                0
            };
            let total = fan + extra;
            assert!(
                total <= pool_size,
                "fan-in {total} exceeds pool {pool_size}"
            );
            let uuid = format!("h{l}-{i}");
            let squash = spec.squashes[squash_index % spec.squashes.len()];
            squash_index += 1;
            neurons.push(neuron("hidden", &uuid, rng.range(-0.1, 0.1), Some(squash)));
            let scale = 1.5 / (total as f64).sqrt();
            for k in 0..total {
                let source = (i * fan + k) % pool_size;
                synapses.push(synapse(
                    &pool_name(l, source),
                    &uuid,
                    rng.range(-scale, scale),
                ));
            }
        }
        pool_size = width;
    }
    for o in 0..OUTPUTS {
        let uuid = format!("output-{o}");
        neurons.push(neuron("output", &uuid, 0.0, Some("IDENTITY")));
        for i in 0..pool_size {
            synapses.push(synapse(
                &format!("h{last}-{i}"),
                &uuid,
                rng.range(-0.3, 0.3),
            ));
        }
    }
    let champion = creature(spec.inputs, OUTPUTS, neurons, synapses);
    validate_source_creature(&champion)
        .map_err(|e| format!("generated champion fails validation: {e}"))?;
    Ok(champion)
}

/// Write (or reuse) the 4-file synthetic corpus.
fn ensure_corpus(dir: &Path, inputs: usize, records: usize, seed: u64) -> Res<()> {
    let width = inputs + OUTPUTS;
    let per_file: Vec<usize> = (0..4)
        .map(|f| records / 4 + usize::from(f < records % 4))
        .collect();
    let paths: Vec<PathBuf> = (0..4).map(|f| dir.join(format!("part-{f}.bin"))).collect();
    let reusable = std::fs::read_dir(dir)
        .map(|rd| rd.count() == 4)
        .unwrap_or(false)
        && paths.iter().zip(&per_file).all(|(p, n)| {
            std::fs::metadata(p)
                .map(|m| m.len() == (n * width * 4) as u64)
                .unwrap_or(false)
        });
    if reusable {
        println!("corpus   reusing {}", dir.display());
        return Ok(());
    }
    if dir.exists() {
        std::fs::remove_dir_all(dir)?;
    }
    std::fs::create_dir_all(dir)?;
    println!("corpus   generating {records} records in {}", dir.display());
    let mut rng = Rng(seed ^ 0xDA7A_0001);
    for (path, &n) in paths.iter().zip(&per_file) {
        let mut w = std::io::BufWriter::new(std::fs::File::create(path)?);
        let mut row = vec![0f32; inputs];
        for _ in 0..n {
            for v in row.iter_mut() {
                *v = rng.range(-1.0, 1.0) as f32;
            }
            let sum: f32 = row.iter().take(8).sum();
            for v in &row {
                w.write_all(&v.to_le_bytes())?;
            }
            for o in 0..OUTPUTS {
                let target = ((o + 1) as f32 * sum).sin() * 0.5;
                w.write_all(&target.to_le_bytes())?;
            }
        }
        w.flush()?;
    }
    Ok(())
}

struct EnhancementFactory {
    ctx: ProducerContext,
    rng: Rng,
    inputs: usize,
    removal_width: usize,
    removals_made: usize,
}

impl EnhancementFactory {
    fn forest(&mut self) -> Enhancement {
        let feature = self.rng.below(self.inputs);
        let threshold = self.rng.range(-0.5, 0.5) as f32;
        let left = self.rng.range(-0.05, 0.05) as f32;
        let right = self.rng.range(-0.05, 0.05) as f32;
        Enhancement::new(
            Payload::ForestPatch {
                patch: Patch::new(
                    0,
                    Node::stump(feature, threshold, left, right),
                    Provenance::default(),
                ),
            },
            &self.ctx,
        )
    }

    /// Distinct layer-1 neurons: the stride is coprime with both layer widths.
    fn removal(&mut self) -> Enhancement {
        let j = (self.removals_made * 7 + 3) % self.removal_width;
        self.removals_made += 1;
        let mean = self.rng.range(-0.5, 0.5);
        Enhancement::new(
            Payload::OckhamRemoval {
                removal: OckhamRemoval {
                    neuron_uuid: format!("h1-{j}"),
                    strategy: RemovalStrategy::MeanAblation { mean },
                },
            },
            &self.ctx,
        )
    }
}

struct Config {
    name: &'static str,
    enhancements: Vec<Enhancement>,
    max_candidates: usize,
}

/// One scorer child process, exactly as `ExternalScorer` builds it.
struct Run {
    wall: f64,
    results: Results,
    stderr: String,
}

fn run_scorer(
    scorer: &Path,
    cohort: bool,
    extra: &[&str],
    creatures: &Path,
    training: &Path,
) -> Res<Run> {
    let mut cmd = Command::new(scorer);
    cmd.arg("--gpu=off");
    if cohort {
        cmd.arg("--cohort");
    }
    cmd.args(extra);
    cmd.arg(creatures).arg(training);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let started = Instant::now();
    let out = cmd
        .output()
        .map_err(|e| format!("cannot run {}: {e}", scorer.display()))?;
    let wall = started.elapsed().as_secs_f64();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if !out.status.success() {
        let tail: String = stderr
            .chars()
            .rev()
            .take(2000)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        return Err(format!(
            "scorer failed ({}) on {} cohort={cohort}:\n{tail}",
            out.status,
            creatures.display()
        )
        .into());
    }
    let results = parse_scorer_output(&String::from_utf8_lossy(&out.stdout)).map_err(|e| {
        format!(
            "scorer output unparseable ({e}); stderr tail:\n{}",
            stderr.chars().take(1000).collect::<String>()
        )
    })?;
    Ok(Run {
        wall,
        results,
        stderr,
    })
}

/// Candidates (non-baseline) best first by delta, ties by label.
fn ranking(results: &Results) -> Vec<(String, f64)> {
    let base = results[BASELINE_LABEL].score;
    let mut rows: Vec<(String, f64)> = results
        .iter()
        .filter(|(k, _)| k.as_str() != BASELINE_LABEL)
        .map(|(k, v)| (k.clone(), v.score - base))
        .collect();
    rows.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
    rows
}

fn winner(rows: &[(String, f64)]) -> Option<(String, f64)> {
    rows.first().filter(|r| r.1 > MIN_IMPROVEMENT).cloned()
}

fn rel_diff(a: f64, b: f64) -> f64 {
    (a - b).abs() / a.abs().max(1e-12)
}

fn check_labels(label: &str, labels: &[String], results: &Results) -> Res<()> {
    for l in labels {
        if !results.contains_key(l) {
            return Err(format!("{label}: scorer returned no result for `{l}`").into());
        }
    }
    Ok(())
}

/// Numbers kept for the per-configuration summary.
struct Sample {
    directory: f64,
    cohort: f64,
    verify: f64,
    parity: bool,
}

struct Context<'a> {
    args: &'a Args,
    training: PathBuf,
    checksum: String,
}

#[allow(clippy::too_many_arguments)]
fn run_repeat(
    cx: &Context,
    name: &str,
    cohort_dir: &Path,
    labels: &[String],
    repeat: usize,
    extra: &[&str],
    verify: bool,
    jsonl: &mut std::fs::File,
) -> Res<Sample> {
    let scorer = &cx.args.scorer;
    let (directory, cohort);
    if repeat.is_multiple_of(2) {
        directory = run_scorer(scorer, false, extra, cohort_dir, &cx.training)?;
        cohort = run_scorer(scorer, true, extra, cohort_dir, &cx.training)?;
    } else {
        cohort = run_scorer(scorer, true, extra, cohort_dir, &cx.training)?;
        directory = run_scorer(scorer, false, extra, cohort_dir, &cx.training)?;
    }
    check_labels(&format!("{name} directory"), labels, &directory.results)?;
    check_labels(&format!("{name} cohort"), labels, &cohort.results)?;

    let hosted = cohort.stderr.contains("[cohort] hosted");
    let fallback = cohort
        .stderr
        .lines()
        .find(|l| l.contains("[cohort] fallback"))
        .map(str::to_string);

    let dir_rows = ranking(&directory.results);
    let coh_rows = ranking(&cohort.results);
    let dir_winner = winner(&dir_rows);
    let coh_winner = winner(&coh_rows);

    let max_rel = directory
        .results
        .iter()
        .map(|(k, d)| rel_diff(d.score, cohort.results[k].score))
        .fold(0.0f64, f64::max);
    let ordering_parity = dir_rows
        .iter()
        .map(|r| &r.0)
        .eq(coh_rows.iter().map(|r| &r.0));
    let winner_parity = dir_winner.as_ref().map(|w| &w.0) == coh_winner.as_ref().map(|w| &w.0);

    let mut verify_wall = 0.0;
    let mut verify_agrees = Value::Null;
    if verify && let Some((label, _)) = &coh_winner {
        let vdir = cx.args.out.join("verify").join(name);
        if vdir.exists() {
            std::fs::remove_dir_all(&vdir)?;
        }
        std::fs::create_dir_all(&vdir)?;
        for stem in [BASELINE_LABEL, label.as_str()] {
            std::fs::copy(
                cohort_dir.join(format!("{stem}.json")),
                vdir.join(format!("{stem}.json")),
            )?;
        }
        let v = run_scorer(scorer, false, extra, &vdir, &cx.training)?;
        verify_wall = v.wall;
        let vrows = ranking(&v.results);
        let agrees = vrows.first().is_some_and(|r| r.1 > MIN_IMPROVEMENT)
            && rel_diff(
                cohort.results[BASELINE_LABEL].score,
                v.results[BASELINE_LABEL].score,
            ) <= VERIFY_REL_TOL
            && v.results
                .get(label)
                .is_some_and(|r| rel_diff(cohort.results[label].score, r.score) <= VERIFY_REL_TOL);
        verify_agrees = Value::Bool(agrees);
    }

    let dir_delta = dir_winner.as_ref().map_or(0.0, |w| w.1);
    let coh_delta = coh_winner.as_ref().map_or(0.0, |w| w.1);
    let line = json!({
        "config": name,
        "shape": cx.args.shape.name(),
        "records": cx.args.records,
        "creatures": labels.len(),
        "repeat": repeat,
        "order": if repeat.is_multiple_of(2) { "directory-first" } else { "cohort-first" },
        "directoryWallSecs": directory.wall,
        "cohortWallSecs": cohort.wall,
        "verifyWallSecs": verify_wall,
        "cohortHosted": hosted,
        "cohortFallback": fallback,
        "maxRelScoreDiff": max_rel,
        "orderingParity": ordering_parity,
        "winnerParity": winner_parity,
        "winner": coh_winner.as_ref().map(|w| w.0.clone()),
        "winnerDelta": coh_delta,
        "verifyAgrees": verify_agrees,
        "deltaPerSecDirectory": dir_delta / directory.wall,
        "deltaPerSecCohort": coh_delta / (cohort.wall + verify_wall),
        "championChecksum": cx.checksum,
    });
    emit(jsonl, &line)?;
    Ok(Sample {
        directory: directory.wall,
        cohort: cohort.wall,
        verify: verify_wall,
        parity: ordering_parity && winner_parity && max_rel <= VERIFY_REL_TOL,
    })
}

fn emit(jsonl: &mut std::fs::File, line: &Value) -> Res<()> {
    let text = serde_json::to_string(line)?;
    println!("{text}");
    writeln!(jsonl, "{text}")?;
    jsonl.flush()?;
    Ok(())
}

fn median(values: &[f64]) -> f64 {
    let mut v = values.to_vec();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

fn min_max(values: &[f64]) -> (f64, f64) {
    values
        .iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), &v| {
            (lo.min(v), hi.max(v))
        })
}

fn summarise(name: &str, samples: &[Sample], jsonl: &mut std::fs::File) -> Res<()> {
    let dir: Vec<f64> = samples.iter().map(|s| s.directory).collect();
    let coh: Vec<f64> = samples.iter().map(|s| s.cohort).collect();
    let both: Vec<f64> = samples.iter().map(|s| s.cohort + s.verify).collect();
    let (md, mc, mb) = (median(&dir), median(&coh), median(&both));
    let parity = samples.iter().all(|s| s.parity);
    let range = |v: &[f64]| {
        let (lo, hi) = min_max(v);
        json!({"min": lo, "max": hi})
    };
    let summary = json!({"summary": {
        "config": name,
        "repeats": samples.len(),
        "medianDirectoryWallSecs": md,
        "medianCohortWallSecs": mc,
        "medianCohortPlusVerifyWallSecs": mb,
        "ratioCohortOverDirectory": mc / md,
        "ratioCohortPlusVerifyOverDirectory": mb / md,
        "directoryRange": range(&dir),
        "cohortRange": range(&coh),
        "cohortPlusVerifyRange": range(&both),
        "allParity": parity,
    }});
    println!(
        "\n== {name}: directory {md:.3}s | cohort {mc:.3}s ({:.2}x) | cohort+verify {mb:.3}s ({:.2}x) | parity {parity}",
        mc / md,
        mb / md
    );
    emit(jsonl, &summary)
}

fn main() -> Res<()> {
    let args = parse_args();
    let spec = spec(args.shape);
    std::fs::create_dir_all(&args.out)?;
    let mut jsonl = std::fs::File::create(args.out.join("cohort-bench.jsonl"))?;

    let champion = build_champion(&spec, args.seed)?;
    let checksum = creature_checksum(&champion)?;
    println!(
        "champion {} shape, {} neurons, {} synapses, checksum {}",
        args.shape.name(),
        champion.neurons.len(),
        champion.synapses.len(),
        &checksum[..16]
    );

    let training = args.out.join("training");
    ensure_corpus(&training, spec.inputs, args.records, args.seed)?;
    let corpus = corpus_info(&training, &TrainingDataConfig::new(spec.inputs, OUTPUTS))?;
    println!(
        "corpus   {} · {} records in {} files",
        corpus.identity, corpus.record_count, corpus.file_count
    );

    let mut factory = EnhancementFactory {
        ctx: ProducerContext {
            producer: "cohort-bench/0".into(),
            base_checksum: checksum.clone(),
            base_score: 0.5,
            improved_score: 0.6,
            corpus_identity: corpus.identity.clone(),
            input_count: spec.inputs,
            output_count: OUTPUTS,
        },
        rng: Rng(args.seed),
        inputs: spec.inputs,
        removal_width: spec.layers[1].0,
        removals_made: 0,
    };
    let mut mixed = Vec::new();
    for _ in 0..4 {
        mixed.push(factory.forest());
        mixed.push(factory.removal());
    }
    let configs = vec![
        Config {
            name: "forest-2",
            enhancements: (0..2).map(|_| factory.forest()).collect(),
            max_candidates: 8,
        },
        Config {
            name: "forest-8-cap8",
            enhancements: (0..8).map(|_| factory.forest()).collect(),
            max_candidates: 8,
        },
        Config {
            name: "mixed-8-uncapped",
            enhancements: mixed,
            max_candidates: 0,
        },
        Config {
            name: "forest-16-uncapped",
            enhancements: (0..16).map(|_| factory.forest()).collect(),
            max_candidates: 0,
        },
    ];

    let cx = Context {
        args: &args,
        training: training.clone(),
        checksum: checksum.clone(),
    };

    struct Staged {
        name: &'static str,
        dir: PathBuf,
        labels: Vec<String>,
    }
    let mut staged = Vec::new();
    for config in &configs {
        let outcome: RebaseOutcome = rebase(&RebaseRequest {
            champion: &champion,
            enhancements: &config.enhancements,
            corpus_identity: &corpus.identity,
            max_candidates: config.max_candidates,
        })?;
        for report in &outcome.reports {
            if let EnhancementOutcome::Incompatible(reason) = &report.outcome {
                println!("  !! {} incompatible: {reason}", report.id);
            }
        }
        for failure in &outcome.combination_failures {
            println!("  !! {failure}");
        }
        println!(
            "cohort   {:<20} {} creatures ({} dropped for cap)",
            config.name,
            outcome.cohort.len(),
            outcome.dropped_for_cap.len()
        );
        if outcome.cohort.len() < 2 {
            return Err(format!("cohort `{}` has fewer than 2 members", config.name).into());
        }
        let dir = args.out.join("cohorts").join(config.name);
        if dir.exists() {
            std::fs::remove_dir_all(&dir)?;
        }
        std::fs::create_dir_all(&dir)?;
        stage(&outcome, &dir)?;
        staged.push(Staged {
            name: config.name,
            dir,
            labels: outcome.cohort.iter().map(|c| c.label.clone()).collect(),
        });
    }

    let mut samples: BTreeMap<&str, Vec<Sample>> = BTreeMap::new();
    for repeat in 0..args.repeats {
        for s in &staged {
            let sample = run_repeat(
                &cx,
                s.name,
                &s.dir,
                &s.labels,
                repeat,
                &[],
                true,
                &mut jsonl,
            )?;
            samples.entry(s.name).or_default().push(sample);
            if s.name == "forest-8-cap8" {
                let sample = run_repeat(
                    &cx,
                    "forest-8-cap8-mae-fallback",
                    &s.dir,
                    &s.labels,
                    repeat,
                    &["--cost", "MAE"],
                    true,
                    &mut jsonl,
                )?;
                samples
                    .entry("forest-8-cap8-mae-fallback")
                    .or_default()
                    .push(sample);
            }
        }
    }

    for s in &staged {
        summarise(s.name, &samples[s.name], &mut jsonl)?;
        if s.name == "forest-8-cap8" {
            summarise(
                "forest-8-cap8-mae-fallback",
                &samples["forest-8-cap8-mae-fallback"],
                &mut jsonl,
            )?;
        }
    }
    Ok(())
}
