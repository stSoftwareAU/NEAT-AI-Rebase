//! Issue #165 differential tests: production `judge`/`judge_cohort` (the
//! unchanged implementation) against the pre-change copy (`legacy_rank`) and
//! the index-permutation ranker, on identical fixed inputs.
//!
//! All arms use the same scorer backend (`scripted`) and a single-threaded
//! scorer; no worker counts exist in this path.

#[path = "../examples/rank_bench/ranking.rs"]
mod ranking;

use std::collections::BTreeMap;
use std::path::Path;

use neat_ai_rebase::engine::{BASELINE_LABEL, RebaseOutcome};
use neat_ai_rebase::scorer::{
    DirectoryScorer, ScoreResult, ScoredCandidate, ScorerError, ScorerMode, ScriptedScorer,
    Verdict, judge, judge_cohort,
};
use ranking::{
    build_verdict_ranked, indexed_rank, judge_cohort_ranked, legacy_rank, scripted_for,
    synthetic_outcome, synthetic_results,
};

type Results = BTreeMap<String, ScoreResult>;

fn assert_identical(a: &Verdict, b: &Verdict) {
    assert_eq!(a, b);
    assert_eq!(
        serde_json::to_string(a).unwrap(),
        serde_json::to_string(b).unwrap()
    );
    assert_eq!(a.baseline.score.to_bits(), b.baseline.score.to_bits());
    assert_eq!(a.baseline.error.to_bits(), b.baseline.error.to_bits());
    assert_eq!(
        a.baseline.complexity_penalty.to_bits(),
        b.baseline.complexity_penalty.to_bits()
    );
    assert_eq!(
        a.baseline.time_taken.to_bits(),
        b.baseline.time_taken.to_bits()
    );
    assert_candidates_identical(a, b);
    match (&a.winner, &b.winner) {
        (None, None) => {}
        (Some(x), Some(y)) => {
            assert_eq!(x.label, y.label);
            assert_eq!(x.checksum, y.checksum);
            assert_eq!(x.applied_ids, y.applied_ids);
            assert_eq!(x.delta.to_bits(), y.delta.to_bits());
        }
        other => panic!("winner mismatch: {other:?}"),
    }
    assert_eq!(a.verification, b.verification);
    match (&a.verification, &b.verification) {
        (None, None) => {}
        (Some(x), Some(y)) => {
            assert_eq!(x.label, y.label);
            assert_eq!(x.confirmed, y.confirmed);
            assert_eq!(x.mode, y.mode);
            assert_eq!(x.delta.to_bits(), y.delta.to_bits());
            assert_eq!(x.baseline.score.to_bits(), y.baseline.score.to_bits());
            assert_eq!(x.baseline.error.to_bits(), y.baseline.error.to_bits());
            assert_eq!(x.result.score.to_bits(), y.result.score.to_bits());
            assert_eq!(x.result.error.to_bits(), y.result.error.to_bits());
        }
        other => panic!("verification mismatch: {other:?}"),
    }
}

fn assert_candidates_identical(a: &Verdict, b: &Verdict) {
    assert_eq!(a.candidates.len(), b.candidates.len());
    for (x, y) in a.candidates.iter().zip(&b.candidates) {
        assert_eq!(x.label, y.label);
        assert_eq!(x.checksum, y.checksum);
        assert_eq!(x.applied_ids, y.applied_ids);
        assert_eq!(x.delta.to_bits(), y.delta.to_bits());
        assert_eq!(x.result.score.to_bits(), y.result.score.to_bits());
        assert_eq!(x.result.error.to_bits(), y.result.error.to_bits());
    }
}

fn labels(v: &Verdict) -> Vec<&str> {
    v.candidates.iter().map(|c| c.label.as_str()).collect()
}

/// Production vs legacy vs indexed. Production is skipped when `scorer` is
/// `None` (large sweeps), leaving legacy against indexed.
fn run_arms(
    outcome: &RebaseOutcome,
    results: &Results,
    scorer: Option<&ScriptedScorer>,
    min: f64,
) -> Vec<Result<Verdict, ScorerError>> {
    let fallback = scripted_for(results);
    let mut arms = Vec::new();
    if let Some(s) = scorer {
        let tmp = tempfile::tempdir().unwrap();
        let staging = tmp.path().join("staging");
        arms.push(judge(
            s,
            outcome,
            tmp.path(),
            &staging,
            min,
            ScorerMode::Full,
        ));
        // The results the production path saw must be the fixed map.
        let seen = s
            .score_directory(&staging, tmp.path(), ScorerMode::Full)
            .unwrap();
        assert_eq!(&seen, results);
    }
    let sc = scorer.unwrap_or(&fallback);
    arms.push(build_verdict_ranked(
        sc,
        outcome,
        results,
        min,
        ScorerMode::Full,
        |v| legacy_rank(v),
    ));
    arms.push(build_verdict_ranked(
        sc,
        outcome,
        results,
        min,
        ScorerMode::Full,
        |v| indexed_rank(v),
    ));
    arms
}

fn check_all(arms: &[Result<Verdict, ScorerError>]) {
    for pair in arms.windows(2) {
        match (&pair[0], &pair[1]) {
            (Ok(a), Ok(b)) => assert_identical(a, b),
            (Err(a), Err(b)) => assert_eq!(a, b),
            other => panic!("arms disagree: {other:?}"),
        }
    }
}

fn run_ok(outcome: &RebaseOutcome, results: &Results, min: f64) -> Verdict {
    let arms = run_arms(outcome, results, Some(&scripted_for(results)), min);
    check_all(&arms);
    arms.into_iter().next().unwrap().expect("verdict")
}

/// A hand-made outcome whose candidates are `labels` in the given order.
fn outcome_with(labels: &[&str]) -> RebaseOutcome {
    let mut o = synthetic_outcome(labels.len(), 1);
    for (c, l) in o.cohort.iter_mut().skip(1).zip(labels) {
        c.label = (*l).to_string();
    }
    o
}

fn results_for(base: f64, cands: &[(&str, f64)]) -> Results {
    let mut r = synthetic_results(&synthetic_outcome(0, 0), 0, None);
    let template = r[BASELINE_LABEL].clone();
    let mk = |score: f64| ScoreResult {
        score,
        error: 1.0 - score,
        ..template.clone()
    };
    r.insert(BASELINE_LABEL.to_string(), mk(base));
    for (l, s) in cands {
        r.insert((*l).to_string(), mk(*s));
    }
    r
}

#[test]
fn empty_cohort_has_no_candidates_and_no_winner() {
    let outcome = synthetic_outcome(0, 7);
    let v = run_ok(&outcome, &results_for(0.5, &[]), 1e-9);
    assert!(v.candidates.is_empty());
    assert!(v.winner.is_none());
    assert_eq!(v.mode, "full");
    assert_eq!(v.scorer_identity, "scripted-scorer");
}

#[test]
fn singleton_winning_candidate_is_the_winner() {
    let outcome = outcome_with(&["only"]);
    let v = run_ok(&outcome, &results_for(0.5, &[("only", 0.75)]), 1e-9);
    assert_eq!(labels(&v), ["only"]);
    assert_eq!(v.candidates[0].delta.to_bits(), 0.25f64.to_bits());
    assert_eq!(v.winner.as_ref().unwrap().label, "only");
}

#[test]
fn singleton_losing_candidate_gives_no_winner() {
    let outcome = outcome_with(&["only"]);
    let v = run_ok(&outcome, &results_for(0.5, &[("only", 0.25)]), 1e-9);
    assert_eq!(labels(&v), ["only"]);
    assert_eq!(v.candidates[0].delta.to_bits(), (-0.25f64).to_bits());
    assert!(v.winner.is_none());
}

#[test]
fn tied_scores_order_by_label_ascending() {
    let outcome = outcome_with(&["e", "c", "a", "d", "b"]);
    let results = results_for(
        0.5,
        &[
            ("e", 0.75),
            ("c", 0.75),
            ("a", 0.5),
            ("d", 0.25),
            ("b", 0.75),
        ],
    );
    let v = run_ok(&outcome, &results, 1e-9);
    assert_eq!(labels(&v), ["b", "c", "e", "a", "d"]);
    assert_eq!(v.winner.as_ref().unwrap().label, "b");
}

#[test]
fn threshold_equality_is_not_a_win_but_just_below_is() {
    let outcome = outcome_with(&["x"]);
    let results = results_for(0.25, &[("x", 0.5)]);
    let v = run_ok(&outcome, &results, 0.25);
    assert_eq!(v.candidates[0].delta.to_bits(), 0.25f64.to_bits());
    assert!(v.winner.is_none());
    let v = run_ok(&outcome, &results, 0.24999);
    assert_eq!(v.candidates[0].delta.to_bits(), 0.25f64.to_bits());
    assert_eq!(v.winner.as_ref().unwrap().label, "x");
}

#[test]
fn missing_baseline_result_is_an_error_in_every_arm() {
    let outcome = outcome_with(&["x"]);
    let mut results = results_for(0.5, &[("x", 0.75)]);
    results.remove(BASELINE_LABEL);
    let scorer = scripted_for(&results).omitting(BASELINE_LABEL);
    let arms = run_arms(&outcome, &results, Some(&scorer), 1e-9);
    assert_eq!(arms.len(), 3);
    for a in &arms {
        assert_eq!(a.as_ref().unwrap_err(), &ScorerError::MissingBaseline);
    }
    check_all(&arms);
}

#[test]
fn missing_candidate_result_names_the_first_in_cohort_order() {
    let outcome = outcome_with(&["c", "a", "b"]);
    let full = results_for(0.5, &[("c", 0.6), ("a", 0.7), ("b", 0.8)]);

    let mut one = full.clone();
    one.remove("a");
    let scorer = scripted_for(&one).omitting("a");
    let arms = run_arms(&outcome, &one, Some(&scorer), 1e-9);
    assert_eq!(arms.len(), 3);
    for a in &arms {
        assert_eq!(
            a.as_ref().unwrap_err(),
            &ScorerError::MissingCandidate("a".into())
        );
    }

    // "c" precedes "a" in cohort order even though "a" sorts first by label.
    let mut two = full;
    two.remove("a");
    two.remove("c");
    let scorer = scripted_for(&two).omitting("a").omitting("c");
    let arms = run_arms(&outcome, &two, Some(&scorer), 1e-9);
    for a in &arms {
        assert_eq!(
            a.as_ref().unwrap_err(),
            &ScorerError::MissingCandidate("c".into())
        );
    }
    check_all(&arms);
}

struct ModeAware {
    cohort: ScriptedScorer,
    full: ScriptedScorer,
}

impl DirectoryScorer for ModeAware {
    fn score_directory(
        &self,
        creature_dir: &Path,
        training_dir: &Path,
        mode: ScorerMode,
    ) -> Result<Results, ScorerError> {
        match mode {
            ScorerMode::Cohort => self
                .cohort
                .score_directory(creature_dir, training_dir, mode),
            _ => self.full.score_directory(creature_dir, training_dir, mode),
        }
    }

    fn identity(&self) -> String {
        "mode-aware".into()
    }
}

/// Production `judge_cohort`, then the pre-change copy with the legacy and
/// indexed rankings, each in its own temp dirs; all three must be identical.
fn cohort_arms(full: ScriptedScorer) -> Verdict {
    let outcome = outcome_with(&["p", "x", "q"]);
    let cohort_results = results_for(0.5, &[("p", 0.6), ("x", 0.9), ("q", 0.7)]);
    let scorer = ModeAware {
        cohort: scripted_for(&cohort_results),
        full,
    };
    let dirs = |t: &tempfile::TempDir| (t.path().join("staging"), t.path().join("verify"));

    let t = tempfile::tempdir().unwrap();
    let (staging, verify) = dirs(&t);
    let production = judge_cohort(&scorer, &outcome, t.path(), &staging, &verify, 1e-9).unwrap();

    let t = tempfile::tempdir().unwrap();
    let (staging, verify) = dirs(&t);
    let legacy = judge_cohort_ranked(&scorer, &outcome, t.path(), &staging, &verify, 1e-9, |v| {
        legacy_rank(v)
    })
    .unwrap();

    let t = tempfile::tempdir().unwrap();
    let (staging, verify) = dirs(&t);
    let indexed = judge_cohort_ranked(&scorer, &outcome, t.path(), &staging, &verify, 1e-9, |v| {
        indexed_rank(v)
    })
    .unwrap();

    assert_identical(&production, &legacy);
    assert_identical(&legacy, &indexed);
    assert_eq!(production.mode, "cohort");
    assert_eq!(labels(&production), ["x", "q", "p"]);
    production
}

#[test]
fn provisional_cohort_winner_rejected_on_verification() {
    // The full pass scores x level with the champion: delta 0.5 - 0.5 = 0.
    let v = cohort_arms(ScriptedScorer::flat(0.5).with("x", 0.5));
    assert!(v.winner.is_none());
    let ver = v.verification.as_ref().expect("verification recorded");
    assert_eq!(ver.label, "x");
    assert!(!ver.confirmed);
    assert_eq!(ver.delta.to_bits(), 0x0000_0000_0000_0000);
}

#[test]
fn provisional_cohort_winner_confirmed_on_verification() {
    // The full pass scores x at 0.75 against 0.5: delta 0.25 = 0x3FD0...0.
    let v = cohort_arms(ScriptedScorer::flat(0.5).with("x", 0.75));
    assert_eq!(v.winner.as_ref().expect("winner kept").label, "x");
    let ver = v.verification.as_ref().expect("verification recorded");
    assert_eq!(ver.label, "x");
    assert!(ver.confirmed);
    assert_eq!(ver.delta.to_bits(), 0x3FD0_0000_0000_0000);
}

#[test]
fn indexed_rank_breaks_full_ties_by_original_position() {
    let mk = |checksum: &str, label: &str, delta: f64| ScoredCandidate {
        label: label.into(),
        checksum: checksum.into(),
        applied_ids: vec![],
        result: ScoreResult {
            score: 0.5 + delta,
            error: 0.5 - delta,
            complexity_penalty: 0.0,
            record_count: 1,
            sample_rate: None,
            gpu_backend: None,
            cost_name: None,
            time_taken: 0.0,
        },
        delta,
    };
    // c1, c3, c5 tie on delta and label; c2, c4 tie on both too.
    let input = vec![
        mk("c0", "a", 0.25),
        mk("c1", "t", 0.5),
        mk("c2", "u", 0.25),
        mk("c3", "t", 0.5),
        mk("c4", "u", 0.25),
        mk("c5", "t", 0.5),
        mk("c6", "z", 0.75),
    ];
    let expected = ["c6", "c1", "c3", "c5", "c0", "c2", "c4"];
    let mut legacy = input.clone();
    legacy_rank(&mut legacy);
    let mut indexed = input;
    indexed_rank(&mut indexed);
    let sums = |v: &[ScoredCandidate]| v.iter().map(|c| c.checksum.clone()).collect::<Vec<_>>();
    assert_eq!(sums(&legacy), expected);
    assert_eq!(sums(&indexed), expected);
}

#[test]
fn seeded_sweep_all_arms_agree() {
    for seed in 0..20u64 {
        for n in [0usize, 1, 2, 3, 8, 9, 64, 257] {
            for ties in [None, Some(2), Some(7)] {
                let outcome = synthetic_outcome(n, seed);
                let results = synthetic_results(&outcome, seed, ties);
                let scorer = scripted_for(&results);
                // Production stages files, so only run it on small cohorts.
                let prod = (n <= 64).then_some(&scorer);
                let arms = run_arms(&outcome, &results, prod, 1e-9);
                check_all(&arms);
                let v = arms.last().unwrap().as_ref().unwrap();
                assert_eq!(v.candidates.len(), n);
                assert!(v.candidates.windows(2).all(|w| {
                    w[0].delta > w[1].delta || (w[0].delta == w[1].delta && w[0].label < w[1].label)
                }));
            }
        }
    }
}
