//! NEAT-AI-scorer as the authoritative rebase judge (Issue #5).
//!
//! Rebase has opinions — a patch that helped before, a prune that was proven,
//! a producer that measured a gain. None of them promote anything. The only
//! thing that promotes a candidate is a full-corpus NEAT-AI-scorer result that
//! beats the **current champion**, measured in the same call as the champion so
//! the two numbers are comparable.
//!
//! ## The contract
//!
//! * The champion is scored as the reserved stem `baseline`, in the same
//!   directory pass as every candidate. A verdict with no baseline result is
//!   not a verdict — it fails closed.
//! * Corpus identity and dimensions are checked before the scorer is spawned.
//! * The improvement must exceed a configured threshold. A tie is not a win:
//!   replacing the champion with an equal-scoring creature costs a population
//!   slot and buys nothing.
//! * Every failure mode — spawn failure, non-zero exit, malformed output, a
//!   missing entry, a non-finite number — yields no candidate. There is no
//!   "assume it was fine" path.
//!
//! ## Why a candidate proven on an ancestor can still lose
//!
//! It was proven against `A`. The champion is `B`. `B` may already contain
//! something that does the same job, may have moved the residuals the patch
//! corrects, or may simply be far enough ahead that the patch no longer pays
//! for its complexity. That is a normal, healthy outcome, and
//! [`Verdict::improved`] is `false` for it.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::engine::{BASELINE_LABEL, RebaseOutcome};

/// One scorer result. `score` is the acceptance metric — **larger is better**.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScoreResult {
    /// `1 - error - complexityPenalty - versionPenalty`.
    pub score: f64,
    /// Mean cost over scored records.
    pub error: f64,
    /// Structural penalty.
    #[serde(default)]
    pub complexity_penalty: f64,
    /// Records scored.
    #[serde(default)]
    pub record_count: u64,
    /// Sample rate when the scorer ran in sample mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<f64>,
    /// Scorer-reported backend label (`cpu-fallback`, `metal`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_backend: Option<String>,
    /// Scorer-reported cost function name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_name: Option<String>,
    /// Scorer wall time in seconds.
    #[serde(default, rename = "timeTaken")]
    pub time_taken: f64,
}

/// How the scorer is asked to run.
///
/// Only [`ScorerMode::Full`] is authoritative on its own. Rebase judges on the
/// full corpus; the sampled mode exists so a caller can screen cheaply before
/// paying for the real pass, and its result may never promote anything. The
/// cohort mode ranks the full corpus cheaply, but [`judge_cohort`] confirms a
/// winner with an ordinary [`ScorerMode::Full`] pass before it may be
/// published.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ScorerMode {
    /// Full canonical corpus, scored by the ordinary directory call — the only
    /// authoritative mode.
    Full,
    /// Full canonical corpus scored as one shared-activation union
    /// (`rust_scorer --cohort`, scorer Issue #683). The numbers rank the
    /// cohort, but a winner is only published after [`judge_cohort`]'s paired
    /// ordinary [`ScorerMode::Full`] pass confirms it (Issue #154).
    Cohort,
    /// Record sub-sampling — a cheap, explicitly non-authoritative screen.
    Sample {
        /// Rate in `(0, 1)`.
        rate: f64,
        /// Stride phase so successive screens see different records.
        phase: u64,
    },
}

impl ScorerMode {
    /// `true` only for [`ScorerMode::Full`].
    pub fn is_authoritative(self) -> bool {
        matches!(self, Self::Full)
    }

    /// Label used in the journal.
    pub fn label(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Cohort => "cohort",
            Self::Sample { .. } => "sample",
        }
    }
}

/// Scorer failure — always fail closed.
#[derive(Debug, Clone, PartialEq)]
pub enum ScorerError {
    /// Could not spawn the binary.
    Spawn(String),
    /// Non-zero exit.
    Failed {
        /// Exit status description.
        status: String,
        /// Tail of stderr.
        stderr: String,
    },
    /// Output was not the expected JSON.
    Malformed(String),
    /// The reserved `baseline` stem is missing from the output.
    MissingBaseline,
    /// A candidate the scorer was given came back without a result.
    MissingCandidate(String),
    /// A score or error was NaN/∞.
    NonFinite(String),
    /// Writing the creature files failed.
    Io(String),
    /// The cohort's baseline is not the champion the caller believes it is.
    BaselineDrift {
        /// Checksum the cohort recorded for the champion.
        expected: String,
        /// Checksum of the creature actually written as `baseline`.
        observed: String,
    },
    /// A non-authoritative mode was offered as the final judge.
    NotAuthoritative(&'static str),
}

impl fmt::Display for ScorerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn(m) => write!(f, "cannot run scorer: {m}"),
            Self::Failed { status, stderr } => write!(f, "scorer failed ({status}): {stderr}"),
            Self::Malformed(m) => write!(f, "scorer output malformed: {m}"),
            Self::MissingBaseline => write!(f, "scorer output has no `baseline` entry"),
            Self::MissingCandidate(k) => {
                write!(f, "scorer output has no entry for candidate `{k}`")
            }
            Self::NonFinite(k) => write!(f, "scorer returned a non-finite result for `{k}`"),
            Self::Io(m) => write!(f, "cannot stage creatures for scoring: {m}"),
            Self::BaselineDrift { expected, observed } => write!(
                f,
                "baseline checksum drifted: cohort recorded {expected}, staged {observed}"
            ),
            Self::NotAuthoritative(mode) => write!(
                f,
                "`{mode}` scoring is not authoritative and may not decide population re-entry"
            ),
        }
    }
}

impl std::error::Error for ScorerError {}

/// Scores a directory of creature JSON files in one corpus pass.
///
/// The trait exists so the race-condition suite can drive the whole pipeline
/// with a scripted scorer, deterministically and without a corpus.
pub trait DirectoryScorer {
    /// Score every `*.json` in `creature_dir` against `training_dir`.
    ///
    /// # Errors
    ///
    /// Any [`ScorerError`]; the caller treats all of them as fail-closed.
    fn score_directory(
        &self,
        creature_dir: &Path,
        training_dir: &Path,
        mode: ScorerMode,
    ) -> Result<BTreeMap<String, ScoreResult>, ScorerError>;

    /// Stable identity of the scorer (binary path or test label), recorded in
    /// the verdict so a surprising result can be traced to what produced it.
    fn identity(&self) -> String;
}

/// The real `rust_scorer` binary.
#[derive(Debug, Clone)]
pub struct ExternalScorer {
    /// Path (or `$PATH` name) of the scorer binary.
    pub binary: PathBuf,
    /// Extra arguments appended verbatim (e.g. `--cost MSE`, `--gpu off`).
    pub extra_args: Vec<String>,
}

impl ExternalScorer {
    /// Scorer at `binary` with no extra arguments.
    pub fn new(binary: impl Into<PathBuf>) -> Self {
        Self {
            binary: binary.into(),
            extra_args: Vec::new(),
        }
    }

    /// Scorer at `binary` with `extra_args` appended to every invocation.
    pub fn with_args(binary: impl Into<PathBuf>, extra_args: Vec<String>) -> Self {
        Self {
            binary: binary.into(),
            extra_args,
        }
    }
}

/// Parse scorer stdout; every entry must be finite and `baseline` must exist.
///
/// # Errors
///
/// [`ScorerError::Malformed`], [`ScorerError::MissingBaseline`] or
/// [`ScorerError::NonFinite`].
pub fn parse_scorer_output(stdout: &str) -> Result<BTreeMap<String, ScoreResult>, ScorerError> {
    let parsed: BTreeMap<String, ScoreResult> =
        serde_json::from_str(stdout.trim()).map_err(|e| ScorerError::Malformed(e.to_string()))?;
    if !parsed.contains_key(BASELINE_LABEL) {
        return Err(ScorerError::MissingBaseline);
    }
    check_finite(&parsed)?;
    Ok(parsed)
}

/// Reject any non-finite score or error.
///
/// JSON has no `NaN` or `Infinity` literal, so a scorer cannot normally hand
/// one over — serde refuses an out-of-range number first. This is the gate for
/// the cases that get past that: an in-band overflow inside the scorer, or a
/// future transport that does carry them. A number Rebase cannot compare is
/// never treated as a score.
///
/// # Errors
///
/// [`ScorerError::NonFinite`] naming the first offending stem.
pub fn check_finite(results: &BTreeMap<String, ScoreResult>) -> Result<(), ScorerError> {
    for (k, v) in results {
        if !v.score.is_finite() || !v.error.is_finite() {
            return Err(ScorerError::NonFinite(k.clone()));
        }
    }
    Ok(())
}

impl DirectoryScorer for ExternalScorer {
    fn score_directory(
        &self,
        creature_dir: &Path,
        training_dir: &Path,
        mode: ScorerMode,
    ) -> Result<BTreeMap<String, ScoreResult>, ScorerError> {
        let mut cmd = Command::new(&self.binary);
        match mode {
            ScorerMode::Full => {}
            ScorerMode::Cohort => {
                cmd.arg("--cohort");
            }
            ScorerMode::Sample { rate, phase } => {
                cmd.arg("--sample-rate")
                    .arg(format!("{rate}"))
                    .arg("--sample-phase")
                    .arg(phase.to_string());
            }
        }
        cmd.args(&self.extra_args);
        cmd.arg(creature_dir).arg(training_dir);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let out = cmd
            .output()
            .map_err(|e| ScorerError::Spawn(format!("{}: {e}", self.binary.display())))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let tail: String = stderr
                .chars()
                .rev()
                .take(2000)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            return Err(ScorerError::Failed {
                status: out.status.to_string(),
                stderr: tail.trim().to_string(),
            });
        }
        parse_scorer_output(&String::from_utf8_lossy(&out.stdout))
    }

    fn identity(&self) -> String {
        self.binary.display().to_string()
    }
}

/// One scored member of the cohort.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScoredCandidate {
    /// Cohort label / scorer file stem.
    pub label: String,
    /// Checksum of the creature scored.
    pub checksum: String,
    /// Enhancement ids this candidate applied.
    pub applied_ids: Vec<String>,
    /// The authoritative result.
    pub result: ScoreResult,
    /// `score - baseline.score`.
    pub delta: f64,
}

/// The authoritative decision.
///
/// The baseline is always represented explicitly, whatever the outcome: a
/// verdict a human cannot check against the champion's own number is not
/// worth reading.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Verdict {
    /// Checksum of the champion that was judged against.
    pub champion_checksum: String,
    /// The champion's own authoritative result.
    pub baseline: ScoreResult,
    /// Every candidate scored, best first.
    pub candidates: Vec<ScoredCandidate>,
    /// The winner, when one beat the champion by more than the threshold.
    pub winner: Option<ScoredCandidate>,
    /// Minimum improvement required to declare a winner.
    pub min_improvement: f64,
    /// Scoring mode used.
    pub mode: String,
    /// Stable identity of the scorer that produced the numbers.
    pub scorer_identity: String,
    /// Backend the scorer reported for the baseline, when it reported one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scorer_backend: Option<String>,
    /// The paired ordinary full-corpus confirmation of a cohort-pass winner
    /// (Issue #154). Absent when no winner reached that stage, and in verdicts
    /// written before it existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<PairedVerification>,
}

/// The ordinary full-corpus pass that confirms (or withdraws) a cohort winner.
///
/// Only the champion and the winner are scored, in an ordinary directory call,
/// so the numbers here are the ones the publication gate actually relies on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedVerification {
    /// The winner's label.
    pub label: String,
    /// The champion's result on the paired pass.
    pub baseline: ScoreResult,
    /// The winner's result on the paired pass.
    pub result: ScoreResult,
    /// `result.score - baseline.score`.
    pub delta: f64,
    /// `delta > min_improvement`; when false the winner is withdrawn.
    pub confirmed: bool,
    /// Scoring mode of the paired pass — always `full`.
    pub mode: String,
}

impl Verdict {
    /// `true` when a candidate beat the champion by more than the threshold.
    pub fn improved(&self) -> bool {
        self.winner.is_some()
    }

    /// The champion's number the publication gate relied on: the paired
    /// ordinary pass when a cohort winner was verified, else the scored pass.
    ///
    /// `baseline`, `candidates` and `winner` keep the preliminary cohort
    /// measurements for the journal; anything published or reported to a
    /// reader uses these accessors instead (Issue #154).
    pub fn authoritative_baseline(&self) -> &ScoreResult {
        self.verification
            .as_ref()
            .map_or(&self.baseline, |v| &v.baseline)
    }

    /// The best candidate's number the publication gate relied on. After a
    /// paired verification this is the verified winner's ordinary-pass result,
    /// whether it was confirmed or withdrawn.
    pub fn authoritative_best(&self) -> Option<&ScoreResult> {
        match &self.verification {
            Some(v) => Some(&v.result),
            None => self.candidates.first().map(|c| &c.result),
        }
    }

    /// The winner's number the publication gate relied on, when there is one.
    pub fn authoritative_winner_result(&self) -> Option<&ScoreResult> {
        self.winner
            .as_ref()
            .map(|w| self.verification.as_ref().map_or(&w.result, |v| &v.result))
    }
}

/// Score the champion and the whole cohort in one authoritative pass, and
/// return the verdict.
///
/// `staging_dir` is created if needed and filled with one JSON file per cohort
/// member, named by its label. Nothing outside it is written, and neither the
/// champion nor the enhancement files are touched.
///
/// # Errors
///
/// Any [`ScorerError`]. Every one of them means no winner: a scorer that
/// cannot be trusted cannot promote anything.
pub fn judge(
    scorer: &dyn DirectoryScorer,
    outcome: &RebaseOutcome,
    training_dir: &Path,
    staging_dir: &Path,
    min_improvement: f64,
    mode: ScorerMode,
) -> Result<Verdict, ScorerError> {
    if !mode.is_authoritative() {
        return Err(ScorerError::NotAuthoritative(mode.label()));
    }
    std::fs::create_dir_all(staging_dir)
        .map_err(|e| ScorerError::Io(format!("{}: {e}", staging_dir.display())))?;
    stage(outcome, staging_dir)?;

    let results = scorer.score_directory(staging_dir, training_dir, mode)?;
    build_verdict(scorer, outcome, &results, min_improvement, mode)
}

/// Score the cohort with the cheap shared-activation pass, then confirm any
/// winner with an ordinary full-corpus pass before it may be published.
///
/// The cohort pass (`--cohort`) ranks every candidate at a fraction of the
/// ordinary cost, but the ordinary directory call stays the final authority
/// (Issue #154). When the cohort pass names a winner, `verify_dir` receives
/// just the champion and that winner and is scored with [`ScorerMode::Full`];
/// the winner survives only if it beats the champion by more than
/// `min_improvement` there too. Otherwise `winner` is `None` — fail closed —
/// and [`Verdict::verification`] records why. With no cohort winner there is no
/// second scorer call.
///
/// `staging_dir` and `verify_dir` are created if needed. Only `*.json` files
/// directly inside `verify_dir` are removed first (stale stems from an earlier
/// run); nothing else is touched.
///
/// # Errors
///
/// Any [`ScorerError`], including [`ScorerError::MissingBaseline`] or
/// [`ScorerError::MissingCandidate`] from the paired pass and
/// [`ScorerError::BaselineDrift`] when the copied baseline is not the
/// champion. Every one of them means no winner.
pub fn judge_cohort(
    scorer: &dyn DirectoryScorer,
    outcome: &RebaseOutcome,
    training_dir: &Path,
    staging_dir: &Path,
    verify_dir: &Path,
    min_improvement: f64,
) -> Result<Verdict, ScorerError> {
    let io = |dir: &Path, e: std::io::Error| ScorerError::Io(format!("{}: {e}", dir.display()));
    std::fs::create_dir_all(staging_dir).map_err(|e| io(staging_dir, e))?;
    stage(outcome, staging_dir)?;

    let mode = ScorerMode::Cohort;
    let results = scorer.score_directory(staging_dir, training_dir, mode)?;
    let mut verdict = build_verdict(scorer, outcome, &results, min_improvement, mode)?;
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
    let observed = crate::creature::sha256_hex(&bytes);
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

/// Turn one scorer pass into a [`Verdict`] labelled with `mode`.
fn build_verdict(
    scorer: &dyn DirectoryScorer,
    outcome: &RebaseOutcome,
    results: &BTreeMap<String, ScoreResult>,
    min_improvement: f64,
    mode: ScorerMode,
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
    candidates.sort_by(|a, b| {
        b.delta
            .partial_cmp(&a.delta)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.label.cmp(&b.label))
    });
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

/// Write every cohort member into `dir` as `<label>.json`, re-checking the
/// baseline's checksum on the way out.
///
/// Public because a caller may want the numbers without a verdict — a sampled
/// screen, for instance, which [`judge`] refuses outright and rightly so.
/// Staging is the part that is safe to share; deciding is not.
///
/// # Errors
///
/// [`ScorerError::Io`] when a creature cannot be written, or
/// [`ScorerError::BaselineDrift`] when the staged baseline is not the champion
/// the cohort was built from.
pub fn stage(outcome: &RebaseOutcome, dir: &Path) -> Result<(), ScorerError> {
    for candidate in &outcome.cohort {
        let json = neat_core::creature_to_json(&candidate.creature)
            .map_err(|e| ScorerError::Io(e.to_string()))?;
        // The champion is what everything is measured against; if what lands
        // on disk is not the creature the cohort was built from, no number
        // produced from it means anything.
        if candidate.is_baseline() {
            let observed = crate::creature::sha256_hex(json.as_bytes());
            if observed != outcome.champion_checksum {
                return Err(ScorerError::BaselineDrift {
                    expected: outcome.champion_checksum.clone(),
                    observed,
                });
            }
        }
        let path = dir.join(format!("{}.json", candidate.label));
        std::fs::write(&path, json)
            .map_err(|e| ScorerError::Io(format!("{}: {e}", path.display())))?;
    }
    Ok(())
}

/// A scripted scorer for tests: every stem's score is looked up by name.
///
/// Public so the race-condition suite in `tests/` can drive the real pipeline
/// end to end without a corpus or a binary.
#[derive(Debug, Clone, Default)]
pub struct ScriptedScorer {
    /// Score per file stem. A stem with no entry gets [`Self::fallback`].
    pub stem_scores: BTreeMap<String, f64>,
    /// Score for any stem not named in [`Self::stem_scores`].
    pub fallback: f64,
    /// When set, every call fails with this error instead of scoring.
    pub failure: Option<ScorerError>,
    /// Stems to omit from the output, to exercise the missing-entry paths.
    pub omit: Vec<String>,
}

impl ScriptedScorer {
    /// A scorer that returns `fallback` for every stem.
    pub fn flat(fallback: f64) -> Self {
        Self {
            fallback,
            ..Self::default()
        }
    }

    /// Set one stem's score.
    #[must_use]
    pub fn with(mut self, stem: &str, score: f64) -> Self {
        self.stem_scores.insert(stem.to_string(), score);
        self
    }

    /// Make every call fail.
    #[must_use]
    pub fn failing(mut self, error: ScorerError) -> Self {
        self.failure = Some(error);
        self
    }

    /// Omit `stem` from the output.
    #[must_use]
    pub fn omitting(mut self, stem: &str) -> Self {
        self.omit.push(stem.to_string());
        self
    }
}

impl DirectoryScorer for ScriptedScorer {
    fn score_directory(
        &self,
        creature_dir: &Path,
        _training_dir: &Path,
        _mode: ScorerMode,
    ) -> Result<BTreeMap<String, ScoreResult>, ScorerError> {
        if let Some(err) = &self.failure {
            return Err(err.clone());
        }
        let mut out = BTreeMap::new();
        let entries = std::fs::read_dir(creature_dir)
            .map_err(|e| ScorerError::Io(format!("{}: {e}", creature_dir.display())))?;
        for entry in entries {
            let entry = entry.map_err(|e| ScorerError::Io(e.to_string()))?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if self.omit.iter().any(|o| o == stem) {
                continue;
            }
            let score = self.stem_scores.get(stem).copied().unwrap_or(self.fallback);
            out.insert(
                stem.to_string(),
                ScoreResult {
                    score,
                    error: 1.0 - score,
                    complexity_penalty: 0.0,
                    record_count: 1000,
                    sample_rate: None,
                    gpu_backend: Some("scripted".into()),
                    cost_name: Some("MSE".into()),
                    time_taken: 0.0,
                },
            );
        }
        Ok(out)
    }

    fn identity(&self) -> String {
        "scripted-scorer".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{RebaseRequest, rebase};
    use crate::enhancement::{Enhancement, Payload, ProducerContext};
    use crate::fixtures::linear_hidden_creature;
    use crate::patch::{Node, Patch, Provenance};

    const CORPUS: &str = "corpus-1";

    fn forest(feature: usize, right: f32) -> Enhancement {
        Enhancement::new(
            Payload::ForestPatch {
                patch: Patch::new(
                    0,
                    Node::stump(feature, 0.5, 0.0, right),
                    Provenance::default(),
                ),
            },
            &ProducerContext {
                producer: "neat-ai-forests/test".into(),
                base_checksum: "base".into(),
                base_score: 0.5,
                improved_score: 0.6,
                corpus_identity: CORPUS.into(),
                input_count: 2,
                output_count: 1,
            },
        )
    }

    fn cohort_of(enhancements: &[Enhancement]) -> RebaseOutcome {
        let champion = linear_hidden_creature(2.0);
        rebase(&RebaseRequest {
            champion: &champion,
            enhancements,
            corpus_identity: CORPUS,
            max_candidates: 0,
        })
        .unwrap()
    }

    fn verdict(
        scorer: &dyn DirectoryScorer,
        outcome: &RebaseOutcome,
    ) -> Result<Verdict, ScorerError> {
        let tmp = tempfile::tempdir().unwrap();
        judge(
            scorer,
            outcome,
            tmp.path(),
            &tmp.path().join("staging"),
            1e-9,
            ScorerMode::Full,
        )
    }

    #[test]
    fn a_better_candidate_wins_and_the_baseline_is_always_recorded() {
        let outcome = cohort_of(&[forest(1, 0.25)]);
        let scorer = ScriptedScorer::flat(0.50).with("single-00", 0.60);
        let v = verdict(&scorer, &outcome).unwrap();
        assert!(v.improved());
        let winner = v.winner.unwrap();
        assert_eq!(winner.label, "single-00");
        assert!((winner.delta - 0.10).abs() < 1e-12);
        assert!((v.baseline.score - 0.50).abs() < 1e-12);
        assert_eq!(v.scorer_identity, "scripted-scorer");
        assert_eq!(v.scorer_backend.as_deref(), Some("scripted"));
    }

    #[test]
    fn a_tie_is_not_an_improvement() {
        let outcome = cohort_of(&[forest(1, 0.25)]);
        let scorer = ScriptedScorer::flat(0.50);
        let v = verdict(&scorer, &outcome).unwrap();
        assert!(!v.improved());
        // The baseline is still there, and so is the candidate's own number.
        assert_eq!(v.candidates.len(), 1);
        assert!((v.candidates[0].delta).abs() < 1e-12);
    }

    #[test]
    fn a_candidate_proven_on_an_ancestor_can_still_lose_on_the_new_champion() {
        // The producer measured +0.1 on its own opening creature. On this
        // champion the same change scores worse — and loses.
        let outcome = cohort_of(&[forest(1, 0.25)]);
        assert!(outcome.reports[0].claimed_gain > 0.0);
        let scorer = ScriptedScorer::flat(0.80).with("single-00", 0.79);
        let v = verdict(&scorer, &outcome).unwrap();
        assert!(!v.improved());
        assert!(v.candidates[0].delta < 0.0);
    }

    #[test]
    fn an_improvement_below_the_threshold_is_refused() {
        let outcome = cohort_of(&[forest(1, 0.25)]);
        let scorer = ScriptedScorer::flat(0.50).with("single-00", 0.5000001);
        let tmp = tempfile::tempdir().unwrap();
        let v = judge(
            &scorer,
            &outcome,
            tmp.path(),
            &tmp.path().join("staging"),
            1e-3,
            ScorerMode::Full,
        )
        .unwrap();
        assert!(!v.improved(), "a gain under the threshold is not a win");
    }

    #[test]
    fn a_scorer_failure_never_produces_a_winner() {
        let outcome = cohort_of(&[forest(1, 0.25)]);
        let scorer = ScriptedScorer::flat(0.5).failing(ScorerError::Failed {
            status: "exit status: 1".into(),
            stderr: "corpus unreadable".into(),
        });
        let err = verdict(&scorer, &outcome).unwrap_err();
        assert!(matches!(err, ScorerError::Failed { .. }), "{err}");
    }

    #[test]
    fn a_missing_baseline_result_fails_closed() {
        let outcome = cohort_of(&[forest(1, 0.25)]);
        let scorer = ScriptedScorer::flat(0.5).omitting("baseline");
        assert_eq!(
            verdict(&scorer, &outcome).unwrap_err(),
            ScorerError::MissingBaseline
        );
    }

    #[test]
    fn a_missing_candidate_result_fails_closed() {
        let outcome = cohort_of(&[forest(1, 0.25)]);
        let scorer = ScriptedScorer::flat(0.5).omitting("single-00");
        assert_eq!(
            verdict(&scorer, &outcome).unwrap_err(),
            ScorerError::MissingCandidate("single-00".into())
        );
    }

    #[test]
    fn baseline_drift_fails_closed() {
        let mut outcome = cohort_of(&[forest(1, 0.25)]);
        outcome.champion_checksum = "not-the-champion".into();
        let scorer = ScriptedScorer::flat(0.5);
        assert!(matches!(
            verdict(&scorer, &outcome).unwrap_err(),
            ScorerError::BaselineDrift { .. }
        ));
    }

    #[test]
    fn a_sampled_screen_may_not_decide() {
        let outcome = cohort_of(&[forest(1, 0.25)]);
        let tmp = tempfile::tempdir().unwrap();
        let err = judge(
            &ScriptedScorer::flat(0.5),
            &outcome,
            tmp.path(),
            &tmp.path().join("staging"),
            0.0,
            ScorerMode::Sample {
                rate: 0.05,
                phase: 0,
            },
        )
        .unwrap_err();
        assert!(
            matches!(err, ScorerError::NotAuthoritative("sample")),
            "{err}"
        );
    }

    #[test]
    fn non_finite_and_malformed_output_fail_closed() {
        assert!(matches!(
            parse_scorer_output("not json").unwrap_err(),
            ScorerError::Malformed(_)
        ));
        assert_eq!(
            parse_scorer_output(r#"{"single-00":{"score":0.1,"error":0.9}}"#).unwrap_err(),
            ScorerError::MissingBaseline
        );
        assert!(matches!(
            parse_scorer_output(r#"{"baseline":{"score":null,"error":0.9}}"#).unwrap_err(),
            ScorerError::Malformed(_)
        ));
        // JSON carries no NaN literal — serde refuses an out-of-range number
        // before the finite gate ever sees it.
        assert!(matches!(
            parse_scorer_output(r#"{"baseline":{"score":1e999,"error":0.9}}"#).unwrap_err(),
            ScorerError::Malformed(_)
        ));
        // The finite gate itself, for anything that does get that far.
        let mut results = BTreeMap::new();
        results.insert(
            "baseline".to_string(),
            ScoreResult {
                score: f64::NAN,
                error: 0.5,
                complexity_penalty: 0.0,
                record_count: 1,
                sample_rate: None,
                gpu_backend: None,
                cost_name: None,
                time_taken: 0.0,
            },
        );
        assert_eq!(
            check_finite(&results).unwrap_err(),
            ScorerError::NonFinite("baseline".into())
        );
    }

    #[test]
    fn candidates_come_back_best_first() {
        let outcome = cohort_of(&[forest(0, 0.25), forest(1, -0.1)]);
        let scorer = ScriptedScorer::flat(0.50)
            .with("bundle", 0.70)
            .with("single-00", 0.55)
            .with("single-01", 0.60);
        let v = verdict(&scorer, &outcome).unwrap();
        let labels: Vec<&str> = v.candidates.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, vec!["bundle", "single-01", "single-00"]);
        assert_eq!(v.winner.unwrap().label, "bundle");
    }

    #[test]
    fn the_scorer_sees_one_file_per_cohort_member() {
        let outcome = cohort_of(&[forest(0, 0.25), forest(1, -0.1)]);
        let tmp = tempfile::tempdir().unwrap();
        let staging = tmp.path().join("staging");
        judge(
            &ScriptedScorer::flat(0.5),
            &outcome,
            tmp.path(),
            &staging,
            1e-9,
            ScorerMode::Full,
        )
        .unwrap();
        let files = std::fs::read_dir(&staging).unwrap().count();
        assert_eq!(files, outcome.cohort.len());
        assert!(staging.join("baseline.json").exists());
    }

    /// Scores the cohort pass and the ordinary pass from separate scripts, so a
    /// test can tell which numbers a verdict carries.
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
        ) -> Result<BTreeMap<String, ScoreResult>, ScorerError> {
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

    fn cohort_verdict(
        scorer: &dyn DirectoryScorer,
        outcome: &RebaseOutcome,
        tmp: &Path,
    ) -> Result<Verdict, ScorerError> {
        judge_cohort(
            scorer,
            outcome,
            tmp,
            &tmp.join("scoring"),
            &tmp.join("verify"),
            1e-9,
        )
    }

    #[test]
    fn a_cohort_winner_is_confirmed_by_the_paired_full_pass() {
        let outcome = cohort_of(&[forest(1, 0.25)]);
        let scorer = ModeAware {
            cohort: ScriptedScorer::flat(0.50).with("single-00", 0.90),
            full: ScriptedScorer::flat(0.40).with("single-00", 0.55),
        };
        let tmp = tempfile::tempdir().unwrap();
        let verify = tmp.path().join("verify");
        std::fs::create_dir_all(&verify).unwrap();
        std::fs::write(verify.join("old.json"), "{}").unwrap();
        std::fs::write(verify.join("keep.txt"), "x").unwrap();

        let v = cohort_verdict(&scorer, &outcome, tmp.path()).unwrap();
        assert_eq!(v.mode, "cohort");
        assert_eq!(v.winner.as_ref().unwrap().label, "single-00");
        // The preliminary cohort numbers stay on record, apart from the paired ones.
        assert!((v.winner.as_ref().unwrap().result.score - 0.90).abs() < 1e-12);
        assert!((v.baseline.score - 0.50).abs() < 1e-12);
        // What a publication reads is the paired ordinary pass.
        assert!((v.authoritative_baseline().score - 0.40).abs() < 1e-12);
        assert!((v.authoritative_winner_result().unwrap().score - 0.55).abs() < 1e-12);
        assert!((v.authoritative_best().unwrap().score - 0.55).abs() < 1e-12);
        let ver = v.verification.as_ref().unwrap();
        assert!(ver.confirmed);
        assert_eq!(ver.label, "single-00");
        assert_eq!(ver.mode, "full");
        assert!((ver.baseline.score - 0.40).abs() < 1e-12);
        assert!((ver.result.score - 0.55).abs() < 1e-12);
        assert!((ver.delta - 0.15).abs() < 1e-12);
        assert!(!verify.join("old.json").exists());
        assert!(verify.join("keep.txt").exists());
    }

    #[test]
    fn a_winner_the_full_pass_does_not_confirm_is_withdrawn() {
        let outcome = cohort_of(&[forest(1, 0.25)]);
        let scorer = ModeAware {
            cohort: ScriptedScorer::flat(0.50).with("single-00", 0.90),
            full: ScriptedScorer::flat(0.50),
        };
        let tmp = tempfile::tempdir().unwrap();
        let v = cohort_verdict(&scorer, &outcome, tmp.path()).unwrap();
        assert!(v.winner.is_none());
        assert!(!v.improved());
        let ver = v.verification.as_ref().unwrap();
        assert!(!ver.confirmed);
        assert!(ver.delta.abs() < 1e-12);
        // The cohort numbers stay on record; the reported ones are the paired pass's.
        assert!((v.candidates[0].result.score - 0.90).abs() < 1e-12);
        assert!(v.authoritative_winner_result().is_none());
        assert!((v.authoritative_baseline().score - 0.50).abs() < 1e-12);
        assert!((v.authoritative_best().unwrap().score - 0.50).abs() < 1e-12);
    }

    #[test]
    fn no_cohort_winner_means_no_second_pass() {
        let outcome = cohort_of(&[forest(1, 0.25)]);
        // A second pass would fail, so reaching a verdict proves there was none.
        let scorer = ModeAware {
            cohort: ScriptedScorer::flat(0.50),
            full: ScriptedScorer::flat(0.50).failing(ScorerError::Failed {
                status: "exit status: 1".into(),
                stderr: "paired pass must not run".into(),
            }),
        };
        let tmp = tempfile::tempdir().unwrap();
        let v = cohort_verdict(&scorer, &outcome, tmp.path()).unwrap();
        assert!(v.winner.is_none());
        assert!(v.verification.is_none());
    }

    #[test]
    fn cohort_mode_is_not_authoritative_and_judge_refuses_it() {
        assert!(!ScorerMode::Cohort.is_authoritative());
        assert_eq!(ScorerMode::Cohort.label(), "cohort");
        let outcome = cohort_of(&[forest(1, 0.25)]);
        let tmp = tempfile::tempdir().unwrap();
        let err = judge(
            &ScriptedScorer::flat(0.5),
            &outcome,
            tmp.path(),
            &tmp.path().join("s"),
            0.0,
            ScorerMode::Cohort,
        )
        .unwrap_err();
        assert!(matches!(err, ScorerError::NotAuthoritative("cohort")));
    }

    #[cfg(unix)]
    #[test]
    fn the_external_scorer_passes_cohort_only_in_cohort_mode() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let make_stub = |name: &str, old: bool| {
            let path = tmp.path().join(name);
            let reject = if old {
                r#"for a in "$@"; do
  if [ "$a" = "--cohort" ]; then
    echo "error: unexpected argument '--cohort' found" >&2
    exit 2
  fi
done"#
            } else {
                ""
            };
            // A cohort-capable scorer answers a `--cohort` request with
            // different numbers from an ordinary one, so the result shows
            // which mode ran.
            let script = format!(
                r#"#!/bin/sh
{reject}
score=0.5
prev=''; dir=''
for a in "$@"; do
  if [ "$a" = "--cohort" ]; then score=0.9; fi
  dir="$prev"; prev="$a"
done
out=''; sep=''
for f in "$dir"/*.json; do
  s=$(basename "$f" .json)
  out="$out$sep\"$s\":{{\"score\":$score,\"error\":0.5}}"
  sep=','
done
echo "{{$out}}"
"#
            );
            std::fs::write(&path, script).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let creatures = tmp.path().join("creatures");
        std::fs::create_dir_all(&creatures).unwrap();
        std::fs::write(creatures.join("baseline.json"), "{}").unwrap();
        std::fs::write(creatures.join("single-00.json"), "{}").unwrap();

        let new = ExternalScorer::new(make_stub("new_scorer", false));
        let r = new
            .score_directory(&creatures, tmp.path(), ScorerMode::Cohort)
            .unwrap();
        assert!(r.contains_key("baseline") && r.contains_key("single-00"));
        assert_eq!(r["single-00"].score, 0.9);
        let full = new
            .score_directory(&creatures, tmp.path(), ScorerMode::Full)
            .unwrap();
        assert_eq!(full["single-00"].score, 0.5);
        assert_eq!(full["baseline"].score, 0.5);

        let old = ExternalScorer::new(make_stub("old_scorer", true));
        match old
            .score_directory(&creatures, tmp.path(), ScorerMode::Cohort)
            .unwrap_err()
        {
            ScorerError::Failed { stderr, .. } => {
                assert!(
                    stderr.contains("unexpected argument '--cohort'"),
                    "{stderr}"
                );
            }
            other => panic!("expected Failed, got {other}"),
        }
        let ordinary = old
            .score_directory(&creatures, tmp.path(), ScorerMode::Full)
            .unwrap();
        assert_eq!(ordinary["single-00"].score, 0.5);
    }

    fn result_json(score: f64) -> String {
        format!(
            r#"{{"score":{score},"error":0.5,"complexityPenalty":0.0,"recordCount":10,"timeTaken":1.0}}"#
        )
    }

    #[test]
    fn an_old_verdict_without_verification_still_parses_and_new_ones_round_trip() {
        let r = result_json(0.5);
        let old = format!(
            r#"{{"championChecksum":"abc","baseline":{r},"candidates":[{{"label":"single-00","checksum":"c","appliedIds":["e1"],"result":{r},"delta":0.0}}],"winner":null,"minImprovement":1e-9,"mode":"full","scorerIdentity":"x"}}"#
        );
        let v: Verdict = serde_json::from_str(&old).unwrap();
        assert!(v.verification.is_none());
        let out = serde_json::to_string(&v).unwrap();
        assert!(!out.contains("verification"));

        let outcome = cohort_of(&[forest(1, 0.25)]);
        let scorer = ModeAware {
            cohort: ScriptedScorer::flat(0.50).with("single-00", 0.90),
            full: ScriptedScorer::flat(0.40).with("single-00", 0.55),
        };
        let tmp = tempfile::tempdir().unwrap();
        let v = cohort_verdict(&scorer, &outcome, tmp.path()).unwrap();
        let back: Verdict = serde_json::from_str(&serde_json::to_string(&v).unwrap()).unwrap();
        assert_eq!(back, v);
        assert!(back.verification.is_some());
    }
}
