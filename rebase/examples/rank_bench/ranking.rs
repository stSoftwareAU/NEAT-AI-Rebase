//! The pre-change verdict construction kept verbatim for issue #165 as the
//! differential reference, plus the experimental index-permutation ranker.
//!
//! Shared by `examples/rank_bench/main.rs` and
//! `tests/verdict_ranking_differential.rs`, which each compile this file as
//! their own module.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::Path;

use neat_ai_rebase::creature::{creature_checksum, sha256_hex};
use neat_ai_rebase::engine::{BASELINE_LABEL, Candidate, RebaseOutcome};
use neat_ai_rebase::fixtures::linear_hidden_creature;
use neat_ai_rebase::scorer::{
    DirectoryScorer, PairedVerification, ScoreResult, ScoredCandidate, ScorerError, ScorerMode,
    ScriptedScorer, Verdict, stage,
};

/// The production comparator: best delta first, ties by label ascending.
fn order(a: &ScoredCandidate, b: &ScoredCandidate) -> Ordering {
    b.delta
        .partial_cmp(&a.delta)
        .unwrap_or(Ordering::Equal)
        .then_with(|| a.label.cmp(&b.label))
}

/// The pre-change ranking: a stable `sort_by` over the candidates themselves.
pub fn legacy_rank(candidates: &mut [ScoredCandidate]) {
    candidates.sort_by(order);
}

/// Ranks by sorting indices, then permutes the candidates once in place.
///
/// The permutation is applied by cycle-following with `swap`: position `k`
/// must receive the element at `idx[k]`, and each visited slot is marked by
/// writing its own index back, so nothing is cloned or separately flagged.
pub fn indexed_rank(candidates: &mut [ScoredCandidate]) {
    let mut idx: Vec<usize> = (0..candidates.len()).collect();
    idx.sort_unstable_by(|&i, &j| order(&candidates[i], &candidates[j]).then(i.cmp(&j)));
    for start in 0..idx.len() {
        let mut cur = start;
        while idx[cur] != start {
            let next = idx[cur];
            candidates.swap(cur, next);
            idx[cur] = cur;
            cur = next;
        }
        idx[cur] = cur;
    }
}

/// Verbatim copy of production `build_verdict` except that the sort is
/// replaced by `rank`.
pub fn build_verdict_ranked<R: FnOnce(&mut Vec<ScoredCandidate>)>(
    scorer: &dyn DirectoryScorer,
    outcome: &RebaseOutcome,
    results: &BTreeMap<String, ScoreResult>,
    min_improvement: f64,
    mode: ScorerMode,
    rank: R,
) -> Result<Verdict, ScorerError> {
    let baseline = results
        .get(BASELINE_LABEL)
        .ok_or(ScorerError::MissingBaseline)?
        .clone();

    let mut candidates = Vec::new();
    for candidate in outcome.candidates() {
        let result = results
            .get(&candidate.label)
            .ok_or_else(|| ScorerError::MissingCandidate(candidate.label.clone()))?
            .clone();
        let delta = result.score - baseline.score;
        candidates.push(ScoredCandidate {
            label: candidate.label.clone(),
            checksum: candidate.checksum.clone(),
            applied_ids: candidate.applied_ids.clone(),
            result,
            delta,
        });
    }
    // Best first; ties broken by label so the ordering is reproducible.
    rank(&mut candidates);
    let winner = candidates
        .first()
        .filter(|c| c.delta > min_improvement)
        .cloned();

    Ok(Verdict {
        champion_checksum: outcome.champion_checksum.clone(),
        scorer_backend: baseline.gpu_backend.clone(),
        baseline,
        candidates,
        winner,
        min_improvement,
        mode: mode.label().to_string(),
        scorer_identity: scorer.identity(),
        verification: None,
    })
}

/// Verbatim pre-change copy of `judge_cohort` with the ranking injected: the
/// cohort verdict comes from `build_verdict_ranked(.., ScorerMode::Cohort, rank)`.
#[allow(dead_code)] // Used by the differential test only.
pub fn judge_cohort_ranked<R: FnOnce(&mut Vec<ScoredCandidate>)>(
    scorer: &dyn DirectoryScorer,
    outcome: &RebaseOutcome,
    training_dir: &Path,
    staging_dir: &Path,
    verify_dir: &Path,
    min_improvement: f64,
    rank: R,
) -> Result<Verdict, ScorerError> {
    let io = |dir: &Path, e: std::io::Error| ScorerError::Io(format!("{}: {e}", dir.display()));
    std::fs::create_dir_all(staging_dir).map_err(|e| io(staging_dir, e))?;
    stage(outcome, staging_dir)?;

    let mode = ScorerMode::Cohort;
    let results = scorer.score_directory(staging_dir, training_dir, mode)?;
    let mut verdict = build_verdict_ranked(scorer, outcome, &results, min_improvement, mode, rank)?;
    let Some(winner) = verdict.winner.clone() else {
        return Ok(verdict);
    };

    std::fs::create_dir_all(verify_dir).map_err(|e| io(verify_dir, e))?;
    for entry in std::fs::read_dir(verify_dir).map_err(|e| io(verify_dir, e))? {
        let path = entry.map_err(|e| io(verify_dir, e))?.path();
        if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("json") {
            std::fs::remove_file(&path).map_err(|e| io(&path, e))?;
        }
    }
    for label in [BASELINE_LABEL, winner.label.as_str()] {
        let name = format!("{label}.json");
        let to = verify_dir.join(&name);
        std::fs::copy(staging_dir.join(&name), &to).map_err(|e| io(&to, e))?;
    }
    let copied = verify_dir.join(format!("{BASELINE_LABEL}.json"));
    let bytes = std::fs::read(&copied).map_err(|e| io(&copied, e))?;
    let observed = sha256_hex(&bytes);
    if observed != outcome.champion_checksum {
        return Err(ScorerError::BaselineDrift {
            expected: outcome.champion_checksum.clone(),
            observed,
        });
    }

    let paired = scorer.score_directory(verify_dir, training_dir, ScorerMode::Full)?;
    let baseline = paired
        .get(BASELINE_LABEL)
        .ok_or(ScorerError::MissingBaseline)?
        .clone();
    let result = paired
        .get(&winner.label)
        .ok_or_else(|| ScorerError::MissingCandidate(winner.label.clone()))?
        .clone();
    let delta = result.score - baseline.score;
    let confirmed = delta > min_improvement;
    verdict.verification = Some(PairedVerification {
        label: winner.label,
        baseline,
        result,
        delta,
        confirmed,
        mode: ScorerMode::Full.label().to_string(),
    });
    if !confirmed {
        verdict.winner = None;
    }
    Ok(verdict)
}

/// Tiny deterministic splitmix64 generator.
pub struct SplitMix64(u64);

impl SplitMix64 {
    /// A generator starting from `seed`.
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// The next 64 random bits.
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `[0, 1)`.
    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Uniform in `0..bound` (`bound > 0`).
    pub fn below(&mut self, bound: usize) -> usize {
        (self.next_u64() % bound as u64) as usize
    }

    fn hex64(&mut self) -> String {
        format!(
            "{:016x}{:016x}{:016x}{:016x}",
            self.next_u64(),
            self.next_u64(),
            self.next_u64(),
            self.next_u64()
        )
    }
}

/// A baseline plus `n` candidates in seeded, shuffled cohort order.
pub fn synthetic_outcome(n: usize, seed: u64) -> RebaseOutcome {
    let mut rng = SplitMix64::new(seed);
    let champion = linear_hidden_creature(2.0);
    // `stage` compares the staged baseline JSON's SHA-256 with this value;
    // `creature_checksum` hashes the same `creature_to_json` output.
    let champion_checksum = creature_checksum(&champion).expect("fixture creature checksums");

    let mut order: Vec<usize> = (0..n).collect();
    for i in (1..n).rev() {
        order.swap(i, rng.below(i + 1));
    }

    let mut cohort = vec![Candidate {
        label: BASELINE_LABEL.to_string(),
        creature: champion.clone(),
        applied_ids: vec![],
        checksum: champion_checksum.clone(),
    }];
    for i in order {
        let ids = 1 + rng.below(12);
        cohort.push(Candidate {
            label: format!("cand-{i:05}"),
            creature: champion.clone(),
            applied_ids: (0..ids).map(|_| rng.hex64()).collect(),
            checksum: rng.hex64(),
        });
    }
    RebaseOutcome {
        champion_checksum,
        reports: vec![],
        cohort,
        dropped_for_cap: vec![],
        combination_failures: vec![],
    }
}

fn scripted_result(score: f64) -> ScoreResult {
    ScoreResult {
        score,
        error: 1.0 - score,
        complexity_penalty: 0.0,
        record_count: 1000,
        sample_rate: None,
        gpu_backend: Some("scripted".into()),
        cost_name: Some("MSE".into()),
        time_taken: 0.0,
    }
}

/// Baseline 0.5; candidates 0.5 plus an offset in `[-0.1, 0.1]`, quantised to
/// `tie_levels` values when given so many scores tie exactly.
pub fn synthetic_results(
    outcome: &RebaseOutcome,
    seed: u64,
    tie_levels: Option<u32>,
) -> BTreeMap<String, ScoreResult> {
    let mut rng = SplitMix64::new(seed ^ 0xA5A5_A5A5_5A5A_5A5A);
    let mut out = BTreeMap::new();
    out.insert(BASELINE_LABEL.to_string(), scripted_result(0.5));
    for c in outcome.candidates() {
        let u = rng.unit();
        let offset = match tie_levels {
            Some(k) if k > 1 => {
                let level = ((u * f64::from(k)) as u32).min(k - 1);
                -0.1 + 0.2 * f64::from(level) / f64::from(k - 1)
            }
            Some(_) => 0.0,
            None => -0.1 + 0.2 * u,
        };
        out.insert(c.label.clone(), scripted_result(0.5 + offset));
    }
    out
}

/// A `ScriptedScorer` that yields exactly `results` for a staged cohort.
pub fn scripted_for(results: &BTreeMap<String, ScoreResult>) -> ScriptedScorer {
    let mut scorer = ScriptedScorer::flat(0.0);
    for (label, r) in results {
        scorer = scorer.with(label, r.score);
    }
    scorer
}
