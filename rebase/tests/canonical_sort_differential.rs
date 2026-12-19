//! Issue #164 differential tests: production
//! `neat_ai_rebase::creature::sort_synapses_canonically` (which forwards to
//! NEAT-AI-core's canonical sorter) against the pre-change copy
//! (`legacy_sort_synapses_canonically`), on identical inputs.
//!
//! Two layers:
//!
//! * direct arm comparisons on hand-built and seeded synthetic creatures,
//!   asserting byte-identical JSON, identical synapse lists (weights compared
//!   by `to_bits`), identical `validate_creature` results (full
//!   `Result<(), CreatureFault>` equality, so error text is compared exactly)
//!   and identical checksums;
//! * replay differentials: real production replays (`ockham::apply`,
//!   `engine::rebase`, `cli::run_with`) whose outputs are re-sorted by both
//!   arms, plus golden literals (candidate labels, checksums, applied patch
//!   ids and the `judge` verdict from a deterministic in-test scorer) that
//!   were recorded with the OLD production body and must still hold after the
//!   swap, unchanged;
//! * side-by-side replays: both sorters are threaded through the production
//!   replay itself via `ockham::apply_with_sorter` and
//!   `engine::rebase_with_sorter`, on identical inputs in one run. The full
//!   results, the candidate bytes and checksums, and the scored `judge`
//!   verdicts must be identical, and a deliberately divergent sorter proves
//!   the seam really reaches the replay. The goldens above are retained.
//!
//! No worker counts exist on this path: the sorter, the engine and the
//! in-test scorer are all single-threaded, so there is no parallelism setting
//! to vary between arms.

#[path = "../examples/sort_bench/legacy.rs"]
mod legacy;

use std::collections::BTreeMap;
use std::path::Path;

use legacy::{Order, Rng, legacy_sort_synapses_canonically, synthetic_creature};
use neat_ai_rebase::cli::{Cli, EXIT_IMPROVED, RebaseSummary, run_with};
use neat_ai_rebase::corpus::corpus_info;
use neat_ai_rebase::creature::{
    CreatureFault, creature_checksum, sort_synapses_canonically, validate_creature,
};
use neat_ai_rebase::engine::{
    EnhancementOutcome, RebaseOutcome, RebaseRequest, rebase, rebase_with_sorter,
};
use neat_ai_rebase::enhancement::{
    Enhancement, OckhamRemoval, Payload, ProducerContext, RemovalStrategy,
};
use neat_ai_rebase::fixtures::{creature, evolved_descendant, neuron, synapse, typed_synapse};
use neat_ai_rebase::ockham;
use neat_ai_rebase::patch::{Node, Patch, Provenance};
use neat_ai_rebase::scorer::{
    DirectoryScorer, ScoreResult, ScorerError, ScorerMode, Verdict, judge,
};
use neat_core::training_data::TrainingDataConfig;
use neat_core::{CreatureExport, compile_creature, creature_to_json, parse_creature_json};

// ---------------------------------------------------------------------------
// Arm comparison
// ---------------------------------------------------------------------------

/// Sort a clone with each arm and assert every observable is identical.
/// Returns the (shared) sorted creature.
fn assert_arms_identical(input: &CreatureExport) -> CreatureExport {
    let mut old = input.clone();
    let mut new = input.clone();
    legacy_sort_synapses_canonically(&mut old);
    sort_synapses_canonically(&mut new);

    assert_eq!(
        creature_to_json(&old).unwrap().as_bytes(),
        creature_to_json(&new).unwrap().as_bytes(),
        "creature_to_json bytes differ"
    );
    assert_eq!(old.synapses.len(), new.synapses.len());
    for (i, (a, b)) in old.synapses.iter().zip(&new.synapses).enumerate() {
        assert_eq!(a.from_uuid, b.from_uuid, "from at {i}");
        assert_eq!(a.to_uuid, b.to_uuid, "to at {i}");
        assert_eq!(a.synapse_type, b.synapse_type, "type at {i}");
        assert_eq!(a.weight.to_bits(), b.weight.to_bits(), "weight at {i}");
    }
    let (va, vb): (Result<(), CreatureFault>, Result<(), CreatureFault>) =
        (validate_creature(&old), validate_creature(&new));
    assert_eq!(va, vb, "validate_creature results differ");
    assert_eq!(
        creature_checksum(&old).unwrap(),
        creature_checksum(&new).unwrap(),
        "checksums differ"
    );
    new
}

fn edges(c: &CreatureExport) -> Vec<String> {
    c.synapses
        .iter()
        .map(|s| format!("{}->{}", s.from_uuid, s.to_uuid))
        .collect()
}

fn weights(c: &CreatureExport) -> Vec<f64> {
    c.synapses.iter().map(|s| s.weight).collect()
}

/// A raw (unsorted, un-validated) creature.
fn raw(
    input: usize,
    output: usize,
    neurons: Vec<neat_core::NeuronExport>,
    synapses: Vec<neat_core::SynapseExport>,
) -> CreatureExport {
    CreatureExport {
        input,
        output,
        neurons,
        synapses,
        semantic_version: Some("4.0.0".into()),
        forward_only: true,
        memetic: None,
    }
}

// ---------------------------------------------------------------------------
// Direct fixtures
// ---------------------------------------------------------------------------

#[test]
fn input_indices_sort_numerically_not_lexicographically() {
    let c = raw(
        12,
        1,
        vec![neuron("output", "output-0", 0.0, Some("IDENTITY"))],
        vec![
            synapse("input-10", "output-0", 0.10),
            synapse("input-2", "output-0", 0.02),
            synapse("input-11", "output-0", 0.11),
            synapse("input-1", "output-0", 0.01),
            synapse("input-9", "output-0", 0.09),
            synapse("input-0", "output-0", 0.00),
        ],
    );
    let sorted = assert_arms_identical(&c);
    assert_eq!(
        edges(&sorted),
        [
            "input-0->output-0",
            "input-1->output-0",
            "input-2->output-0",
            "input-9->output-0",
            "input-10->output-0",
            "input-11->output-0",
        ]
    );
    let pos = |name: &str| sorted.synapses.iter().position(|s| s.from_uuid == name);
    assert!(pos("input-2") < pos("input-10"));
}

#[test]
fn unknown_and_malformed_endpoints_sort_last_in_stable_order() {
    // Width 3: `input-0..=2` are inputs. The neuron literally named `input-1`
    // is listed first, so it owns the name and sits at index 3.
    let c = raw(
        3,
        1,
        vec![
            neuron("hidden", "input-1", 0.0, Some("IDENTITY")),
            neuron("hidden", "h", 0.0, Some("IDENTITY")),
            neuron("output", "output-0", 0.0, Some("IDENTITY")),
        ],
        vec![
            synapse("ghost", "h", 1.0),     // unknown from
            synapse("input-3", "h", 2.0),   // N >= input width
            synapse("h", "ghost", 3.0),     // unknown to
            synapse("input-02", "h", 4.0),  // leading zero
            synapse("input-1", "h", 5.0),   // the neuron, not the input
            synapse("input-", "h", 6.0),    // no digits
            synapse("input-2", "h", 7.0),   // real input
            synapse("input-+1", "h", 8.0),  // plus sign
            synapse("input-0", "h", 9.0),   // real input
            synapse("h", "output-0", 10.0), // ordinary
        ],
    );
    let sorted = assert_arms_identical(&c);
    assert_eq!(
        edges(&sorted),
        [
            "input-0->h",
            "input-2->h",
            "input-1->h", // the neuron `input-1` (index 3)
            "h->output-0",
            "h->ghost",
            // (MAX, h): unknown from, kept in input order.
            "ghost->h",
            "input-3->h",
            "input-02->h",
            "input-->h",
            "input-+1->h",
        ]
    );
    assert_eq!(
        weights(&sorted),
        [9.0, 7.0, 5.0, 10.0, 3.0, 1.0, 2.0, 4.0, 6.0, 8.0]
    );
}

#[test]
fn duplicate_triples_keep_their_original_order_and_fail_identically() {
    let c = raw(
        2,
        1,
        vec![
            neuron("hidden", "h", 0.0, Some("IDENTITY")),
            neuron("output", "output-0", 0.0, Some("IDENTITY")),
        ],
        vec![
            synapse("h", "output-0", 1.0),
            synapse("input-0", "h", 0.3),
            synapse("input-1", "h", 0.9),
            synapse("input-0", "h", 0.1),
            synapse("input-0", "h", 0.2),
        ],
    );
    let sorted = assert_arms_identical(&c);
    assert_eq!(weights(&sorted), [0.3, 0.1, 0.2, 0.9, 1.0]);
    assert!(
        matches!(
            validate_creature(&sorted),
            Err(CreatureFault::DuplicateSynapse(_))
        ),
        "{:?}",
        validate_creature(&sorted)
    );
}

#[test]
fn if_branch_roles_sort_by_role_rank_condition_negative_positive() {
    let c = raw(
        1,
        1,
        vec![
            neuron("hidden", "src", 0.0, Some("IDENTITY")),
            neuron("hidden", "if1", 0.0, Some("IF")),
            neuron("output", "output-0", 0.0, Some("IDENTITY")),
        ],
        vec![
            typed_synapse("src", "if1", 3.0, "negative"),
            typed_synapse("src", "if1", 1.0, "condition"),
            typed_synapse("src", "if1", 2.0, "positive"),
            synapse("if1", "output-0", 4.0),
            synapse("input-0", "src", 5.0),
        ],
    );
    let sorted = assert_arms_identical(&c);
    let roles: Vec<_> = sorted
        .synapses
        .iter()
        .map(|s| s.synapse_type.as_deref())
        .collect();
    assert_eq!(
        roles,
        [
            None,
            Some("condition"),
            Some("negative"),
            Some("positive"),
            None
        ]
    );
    assert_eq!(weights(&sorted), [5.0, 1.0, 3.0, 2.0, 4.0]);
}

#[test]
fn partially_sorted_graft_fixture_matches() {
    let mut c = synthetic_creature(200, Order::Sorted, 164);
    // The base must start canonical: both arms leave the real creature (with
    // its inputs and neurons, so every endpoint resolves) unchanged.
    let base_edges = edges(&c);
    let mut base_old = c.clone();
    let mut base_new = c.clone();
    legacy_sort_synapses_canonically(&mut base_old);
    sort_synapses_canonically(&mut base_new);
    assert_eq!(edges(&base_old), base_edges, "legacy moved the base");
    assert_eq!(edges(&base_new), base_edges, "core moved the base");
    // A graft appends new neurons and edges after the sorted champion.
    c.neurons.insert(
        c.neurons.len() - c.output,
        neuron("hidden", "graft-1", 0.0, Some("IDENTITY")),
    );
    c.synapses.push(synapse("input-1", "graft-1", 0.5));
    c.synapses.push(synapse("input-0", "graft-1", 0.25));
    c.synapses.push(synapse("graft-1", "output-0", 1.0));
    let before = edges(&c);
    let mut probe = c.clone();
    sort_synapses_canonically(&mut probe);
    assert_ne!(
        edges(&probe),
        before,
        "the appended fixture must not already be canonical"
    );
    let sorted = assert_arms_identical(&c);
    assert_eq!(sorted.synapses.len(), 203);
    assert_ne!(edges(&sorted), before, "the appended edges must move");
    // The graft edges land in neuron-index order: input-0 before input-1.
    let pos = |f: &str, t: &str| {
        sorted
            .synapses
            .iter()
            .position(|s| s.from_uuid == f && s.to_uuid == t)
            .unwrap()
    };
    assert!(pos("input-0", "graft-1") < pos("input-1", "graft-1"));
    assert!(pos("input-1", "graft-1") < pos("graft-1", "output-0"));
    validate_creature(&sorted).unwrap();
}

#[test]
fn pruning_fixture_with_bypass_edges_matches() {
    let base = synthetic_creature(300, Order::Sorted, 7);
    let victim = "h10";
    let mut c = base.clone();
    let incoming: Vec<_> = c
        .synapses
        .iter()
        .filter(|s| s.to_uuid == victim)
        .cloned()
        .collect();
    let outgoing: Vec<_> = c
        .synapses
        .iter()
        .filter(|s| s.from_uuid == victim)
        .cloned()
        .collect();
    assert!(!incoming.is_empty() && !outgoing.is_empty());
    c.neurons.retain(|n| n.uuid != victim);
    c.synapses
        .retain(|s| s.from_uuid != victim && s.to_uuid != victim);
    let kept = c.synapses.len();
    for i in &incoming {
        for o in &outgoing {
            // Bypass edges are appended; a duplicate is possible and must be
            // handled identically.
            c.synapses
                .push(synapse(&i.from_uuid, &o.to_uuid, i.weight * o.weight));
        }
    }
    assert!(c.synapses.len() > kept);
    let sorted = assert_arms_identical(&c);
    assert_eq!(sorted.synapses.len(), c.synapses.len());
    // Index of every surviving neuron shifted down by one, so the sorted list
    // can only equal the pre-prune order if nothing moved: it must differ.
    assert_ne!(edges(&sorted)[kept..], edges(&c)[kept..]);
}

#[test]
fn sorted_input_is_a_fixed_point_for_both_arms() {
    let c = synthetic_creature(500, Order::Sorted, 3);
    let sorted = assert_arms_identical(&c);
    assert_eq!(edges(&sorted), edges(&c));
    validate_creature(&sorted).unwrap();
}

#[test]
fn seeded_sweep_matches_across_sizes_orders_and_seeds() {
    let mut checked = 0usize;
    let mut moved = 0usize;
    for seed in 0..20u64 {
        for n in [0usize, 1, 2, 3, 10, 100, 1000] {
            for order in Order::ALL {
                let c = synthetic_creature(n, order, seed);
                assert_eq!(c.synapses.len(), n, "n={n} {order:?} seed={seed}");
                let sorted = assert_arms_identical(&c);
                if edges(&sorted) != edges(&c) {
                    moved += 1;
                }
                checked += 1;
            }
        }
    }
    assert_eq!(checked, 20 * 7 * 3);
    // Random and appended layouts of 100/1000 synapses must actually move
    // (only the sizes 100 and 1000 qualify: 2 sizes * 2 orders * 20 seeds = 80
    // fixtures at least).
    assert!(moved >= 80, "only {moved} fixtures were reordered");
}

#[test]
fn large_synthetic_creatures_validate_after_sorting() {
    for order in Order::ALL {
        let c = synthetic_creature(1000, order, 164);
        let sorted = assert_arms_identical(&c);
        assert_eq!(validate_creature(&sorted), Ok(()), "{order:?}");
    }
}

// ---------------------------------------------------------------------------
// Replay differential
// ---------------------------------------------------------------------------

/// Both arms must leave `c` byte-identical (it is already canonical).
fn assert_resort_is_a_noop(c: &CreatureExport, what: &str) {
    let json = creature_to_json(c).unwrap();
    let mut old = c.clone();
    let mut new = c.clone();
    legacy_sort_synapses_canonically(&mut old);
    sort_synapses_canonically(&mut new);
    assert_eq!(
        creature_to_json(&old).unwrap(),
        json,
        "{what}: legacy moved it"
    );
    assert_eq!(
        creature_to_json(&new).unwrap(),
        json,
        "{what}: core moved it"
    );
}

fn ancestor() -> CreatureExport {
    evolved_descendant(2.0, 0.5)
}

/// Ancestor plus `h3`, reading `input-1`.
fn fleet_champion() -> CreatureExport {
    let source = ancestor();
    let mut neurons: Vec<_> = source
        .neurons
        .iter()
        .filter(|n| n.neuron_type != "output")
        .cloned()
        .collect();
    neurons.push(neuron("hidden", "h3", 0.0, Some("IDENTITY")));
    neurons.extend(
        source
            .neurons
            .iter()
            .filter(|n| n.neuron_type == "output")
            .cloned(),
    );
    let mut synapses = source.synapses.clone();
    synapses.push(synapse("input-1", "h3", 0.75));
    synapses.push(synapse("h3", "output-0", 1.0));
    creature(source.input, source.output, neurons, synapses)
}

const CORPUS: &str = "corpus-164";

fn context(corpus_identity: &str) -> ProducerContext {
    ProducerContext {
        producer: "neat-ai-test/164".into(),
        base_checksum: creature_checksum(&ancestor()).unwrap(),
        base_score: 0.5,
        improved_score: 0.6,
        corpus_identity: corpus_identity.into(),
        input_count: 2,
        output_count: 1,
    }
}

fn first_patch() -> Patch {
    Patch::new(
        0,
        Node::stump(0, 0.25, 0.0, 0.01),
        Provenance {
            strategy: "histogram-stump".into(),
            backend: "cpu".into(),
            predicted_gain: 1.5,
            affected_records: 100,
            search_records: 1000,
            incumbent_checksum: "abc".into(),
            seed: Some(7),
            notes: vec!["sampled".into()],
            quantise: None,
        },
    )
}

fn second_patch() -> Patch {
    Patch::new(0, Node::stump(1, 0.5, -0.02, 0.0), Provenance::default())
}

fn removal(uuid: &str, mean: f64) -> OckhamRemoval {
    OckhamRemoval {
        neuron_uuid: uuid.into(),
        strategy: RemovalStrategy::MeanAblation { mean },
    }
}

fn enhancements(corpus_identity: &str) -> Vec<Enhancement> {
    let ctx = context(corpus_identity);
    vec![
        Enhancement::new(
            Payload::OckhamRemoval {
                removal: removal("h1", 0.25),
            },
            &ctx,
        ),
        Enhancement::new(
            Payload::ForestPatch {
                patch: first_patch(),
            },
            &ctx,
        ),
        Enhancement::new(
            Payload::ForestPatch {
                patch: second_patch(),
            },
            &ctx,
        ),
    ]
}

fn replay_outcome() -> RebaseOutcome {
    let champion = fleet_champion();
    let enhancements = enhancements(CORPUS);
    rebase(&RebaseRequest {
        champion: &champion,
        enhancements: &enhancements,
        corpus_identity: CORPUS,
        max_candidates: 0,
    })
    .unwrap()
}

/// Deterministic in-test scorer: compile each staged creature, run it on
/// fixed seeded inputs and report `error` = mean squared error against a fixed
/// target, `score = 1 - error` (larger is better, as the scorer contract
/// requires).
struct MseScorer;

impl MseScorer {
    fn target(_x0: f32, x1: f32) -> f32 {
        0.25 + 1.25 * x1
    }
}

impl DirectoryScorer for MseScorer {
    fn score_directory(
        &self,
        creature_dir: &Path,
        _training_dir: &Path,
        _mode: ScorerMode,
    ) -> Result<BTreeMap<String, ScoreResult>, ScorerError> {
        let mut rng = Rng::new(164);
        let inputs: Vec<(f32, f32)> = (0..32)
            .map(|_| {
                let mut unit = || (rng.below(20_001) as f32 - 10_000.0) / 10_000.0;
                (unit(), unit())
            })
            .collect();
        let mut out = BTreeMap::new();
        let io = |e: std::io::Error| ScorerError::Io(e.to_string());
        for entry in std::fs::read_dir(creature_dir).map_err(io)? {
            let path = entry.map_err(io)?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let stem = path.file_stem().unwrap().to_str().unwrap().to_string();
            let text = std::fs::read_to_string(&path).map_err(io)?;
            let creature =
                parse_creature_json(&text).map_err(|e| ScorerError::Io(e.to_string()))?;
            let mut net =
                compile_creature(&creature).map_err(|e| ScorerError::Io(e.to_string()))?;
            let mut total = 0.0_f64;
            for &(x0, x1) in &inputs {
                let got = net.activate(&[x0, x1], 1)[0];
                let diff = f64::from(got) - f64::from(Self::target(x0, x1));
                total += diff * diff;
            }
            let mse = total / inputs.len() as f64;
            out.insert(
                stem,
                ScoreResult {
                    score: 1.0 - mse,
                    error: mse,
                    complexity_penalty: 0.0,
                    record_count: inputs.len() as u64,
                    sample_rate: None,
                    gpu_backend: Some("in-test".into()),
                    cost_name: Some("MSE".into()),
                    time_taken: 0.0,
                },
            );
        }
        Ok(out)
    }

    fn identity(&self) -> String {
        "in-test-mse".into()
    }
}

#[test]
fn ockham_replay_output_is_a_fixed_point_of_both_sorters() {
    let champion = fleet_champion();
    let out = ockham::apply(&removal("h1", 0.25), &champion).unwrap();
    let neat_ai_rebase::Application::Applied {
        creature: replayed,
        removed_uuids,
        ..
    } = out
    else {
        panic!("the removal must apply");
    };
    assert_eq!(removed_uuids, ["h1"]);
    assert!(replayed.neurons.iter().all(|n| n.uuid != "h1"));
    assert_resort_is_a_noop(&replayed, "ockham::apply");
    // And both arms agree on a deliberately scrambled copy.
    let mut scrambled = (*replayed).clone();
    Rng::new(5).shuffle(&mut scrambled.synapses);
    let sorted = assert_arms_identical(&scrambled);
    assert_eq!(
        creature_to_json(&sorted).unwrap(),
        creature_to_json(&replayed).unwrap()
    );
}

#[test]
fn ockham_replay_on_a_large_synthetic_creature_matches() {
    let champion = synthetic_creature(400, Order::Appended, 164);
    let sorted_champion = assert_arms_identical(&champion);
    let replayed = ockham::apply(&removal("h12", 0.0), &sorted_champion);
    match replayed {
        Ok(neat_ai_rebase::Application::Applied { creature, .. }) => {
            assert!(creature.neurons.iter().all(|n| n.uuid != "h12"));
            assert_resort_is_a_noop(&creature, "large ockham::apply");
        }
        other => panic!("expected the removal to apply: {other:?}"),
    }
}

fn judge_outcome(outcome: &RebaseOutcome, dir: &Path, staging: &Path) -> Verdict {
    judge(&MseScorer, outcome, dir, staging, 1e-9, ScorerMode::Full).unwrap()
}

/// What the cohort and the verdict recorded, in a form that can be pinned.
#[derive(Debug, PartialEq)]
struct Observed {
    labels: Vec<String>,
    checksums: Vec<String>,
    applied_ids: Vec<Vec<String>>,
    baseline_bits: u64,
    ranked: Vec<(String, u64)>,
    winner: Option<(String, u64)>,
}

fn observe() -> Observed {
    observe_outcome(&replay_outcome())
}

fn observe_outcome(outcome: &RebaseOutcome) -> Observed {
    for c in &outcome.cohort {
        assert_resort_is_a_noop(&c.creature, &c.label);
        // The recorded checksum is the checksum of the re-sorted creature too.
        let mut again = c.creature.clone();
        sort_synapses_canonically(&mut again);
        assert_eq!(creature_checksum(&again).unwrap(), c.checksum);
    }
    let tmp = tempfile::tempdir().unwrap();
    let staging = tmp.path().join("staging");
    let verdict = judge_outcome(outcome, tmp.path(), &staging);
    Observed {
        labels: outcome.cohort.iter().map(|c| c.label.clone()).collect(),
        checksums: outcome.cohort.iter().map(|c| c.checksum.clone()).collect(),
        applied_ids: outcome
            .cohort
            .iter()
            .map(|c| c.applied_ids.clone())
            .collect(),
        baseline_bits: verdict.baseline.score.to_bits(),
        ranked: verdict
            .candidates
            .iter()
            .map(|c| (c.label.clone(), c.result.score.to_bits()))
            .collect(),
        winner: verdict
            .winner
            .as_ref()
            .map(|w| (w.label.clone(), w.result.score.to_bits())),
    }
}

// ---------------------------------------------------------------------------
// Side-by-side replay through the production seam
// ---------------------------------------------------------------------------

fn assert_applications_identical(
    legacy: &Result<neat_ai_rebase::Application, neat_ai_rebase::Incompatibility>,
    core: &Result<neat_ai_rebase::Application, neat_ai_rebase::Incompatibility>,
    what: &str,
) -> bool {
    assert_eq!(legacy, core, "{what}: results differ");
    let (
        Ok(neat_ai_rebase::Application::Applied {
            creature: a,
            added_uuids: add_a,
            removed_uuids: rem_a,
        }),
        Ok(neat_ai_rebase::Application::Applied {
            creature: b,
            added_uuids: add_b,
            removed_uuids: rem_b,
        }),
    ) = (legacy, core)
    else {
        return false;
    };
    assert_eq!(
        creature_to_json(a).unwrap().as_bytes(),
        creature_to_json(b).unwrap().as_bytes(),
        "{what}: creature_to_json bytes differ"
    );
    assert_eq!(add_a, add_b, "{what}: added_uuids");
    assert_eq!(rem_a, rem_b, "{what}: removed_uuids");
    assert_eq!(a.neurons.len(), b.neurons.len(), "{what}: neuron count");
    for (x, y) in a.neurons.iter().zip(&b.neurons) {
        assert_eq!(x.uuid, y.uuid, "{what}: neuron uuid");
        assert_eq!(
            x.bias.to_bits(),
            y.bias.to_bits(),
            "{what}: bias {}",
            x.uuid
        );
    }
    assert_eq!(a.synapses.len(), b.synapses.len(), "{what}: synapse count");
    for (i, (x, y)) in a.synapses.iter().zip(&b.synapses).enumerate() {
        assert_eq!(x.from_uuid, y.from_uuid, "{what}: from at {i}");
        assert_eq!(x.to_uuid, y.to_uuid, "{what}: to at {i}");
        assert_eq!(
            x.weight.to_bits(),
            y.weight.to_bits(),
            "{what}: weight at {i}"
        );
    }
    true
}

fn replay_both(removal: &OckhamRemoval, target: &CreatureExport, what: &str) -> bool {
    let legacy = ockham::apply_with_sorter(removal, target, legacy_sort_synapses_canonically);
    let core = ockham::apply_with_sorter(removal, target, sort_synapses_canonically);
    assert_applications_identical(&legacy, &core, what)
}

#[test]
fn ockham_replay_with_each_sorter_is_identical() {
    let champion = fleet_champion();
    let identity = |uuid: &str| OckhamRemoval {
        neuron_uuid: uuid.into(),
        strategy: RemovalStrategy::IdentityCollapse,
    };
    assert!(replay_both(
        &removal("h1", 0.25),
        &champion,
        "fleet mean h1"
    ));
    assert!(replay_both(&identity("h3"), &champion, "fleet identity h3"));

    // Refused cases: both arms must return the identical `Err`.
    for (what, r) in [
        ("not hidden", removal("output-0", 0.0)),
        ("not hidden identity", identity("output-0")),
        ("non-finite mean", removal("h1", f64::NAN)),
    ] {
        let legacy = ockham::apply_with_sorter(&r, &champion, legacy_sort_synapses_canonically);
        let core = ockham::apply_with_sorter(&r, &champion, sort_synapses_canonically);
        // NaN never equals itself, so compare the refusals by text.
        match (&legacy, &core) {
            (Err(a), Err(b)) => assert_eq!(a.to_string(), b.to_string(), "{what}"),
            other => panic!("{what}: expected two refusals, got {other:?}"),
        }
    }
    // An unknown uuid is not a refusal: both arms report it already absent.
    for r in [removal("ghost", 0.0), identity("ghost")] {
        let legacy = ockham::apply_with_sorter(&r, &champion, legacy_sort_synapses_canonically);
        let core = ockham::apply_with_sorter(&r, &champion, sort_synapses_canonically);
        assert_eq!(legacy, core);
        assert_eq!(legacy, Ok(neat_ai_rebase::Application::AlreadyPresent));
    }

    let mut applied = 0usize;
    let mut total = 0usize;
    for n in [100usize, 2000] {
        let canonical = assert_arms_identical(&synthetic_creature(n, Order::Appended, 164));
        for hidden in [1usize, 2, 5, 9, 14] {
            let uuid = format!("h{hidden}");
            for r in [removal(&uuid, 0.125), identity(&uuid)] {
                total += 1;
                if replay_both(&r, &canonical, &format!("n={n} {uuid} {:?}", r.strategy)) {
                    applied += 1;
                }
            }
        }
    }
    assert_eq!(total, 20);
    assert!(
        applied > 0,
        "no synthetic replay applied: the loop is vacuous"
    );
}

/// Per-candidate and verdict observables compared exactly between arms.
fn assert_outcomes_identical(legacy: &RebaseOutcome, core: &RebaseOutcome) {
    assert_eq!(legacy, core, "RebaseOutcomes differ");
    assert_eq!(legacy.cohort.len(), core.cohort.len());
    for (a, b) in legacy.cohort.iter().zip(&core.cohort) {
        assert_eq!(a.label, b.label);
        assert_eq!(a.applied_ids, b.applied_ids, "{}", a.label);
        assert_eq!(a.checksum, b.checksum, "{}", a.label);
        assert_eq!(
            creature_to_json(&a.creature).unwrap().as_bytes(),
            creature_to_json(&b.creature).unwrap().as_bytes(),
            "{}: bytes differ",
            a.label
        );
    }
}

type Bits = (String, u64, u64);

fn verdict_bits(v: &Verdict) -> (u64, u64, Vec<Bits>, Option<Bits>) {
    let bits =
        |label: &str, r: &ScoreResult| (label.to_string(), r.score.to_bits(), r.error.to_bits());
    (
        v.baseline.score.to_bits(),
        v.baseline.error.to_bits(),
        v.candidates
            .iter()
            .map(|c| bits(&c.label, &c.result))
            .collect(),
        v.winner.as_ref().map(|w| bits(&w.label, &w.result)),
    )
}

#[test]
fn engine_replay_and_verdict_with_each_sorter_are_identical() {
    let champion = fleet_champion();
    let enhancements = enhancements(CORPUS);
    let request = RebaseRequest {
        champion: &champion,
        enhancements: &enhancements,
        corpus_identity: CORPUS,
        max_candidates: 0,
    };
    let legacy = rebase_with_sorter(&request, legacy_sort_synapses_canonically).unwrap();
    let core = rebase_with_sorter(&request, sort_synapses_canonically).unwrap();
    assert_outcomes_identical(&legacy, &core);
    assert_eq!(core, replay_outcome(), "the seam must equal production");

    let tmp_legacy = tempfile::tempdir().unwrap();
    let tmp_core = tempfile::tempdir().unwrap();
    let v_legacy = judge_outcome(
        &legacy,
        tmp_legacy.path(),
        &tmp_legacy.path().join("staging"),
    );
    let v_core = judge_outcome(&core, tmp_core.path(), &tmp_core.path().join("staging"));
    assert_eq!(verdict_bits(&v_legacy), verdict_bits(&v_core));
    assert!(v_core.winner.is_some());

    // The legacy arm reproduces the goldens recorded with the old body.
    assert_observed_matches_golden(&observe_outcome(&legacy));
    assert_observed_matches_golden(&observe_outcome(&core));

    // Larger synthetic cohort (no scoring: MseScorer only handles 2 inputs).
    let synthetic = assert_arms_identical(&synthetic_creature(400, Order::Appended, 164));
    let ctx = ProducerContext {
        producer: "neat-ai-test/164".into(),
        base_checksum: creature_checksum(&synthetic).unwrap(),
        base_score: 0.5,
        improved_score: 0.6,
        corpus_identity: CORPUS.into(),
        input_count: synthetic.input,
        output_count: synthetic.output,
    };
    let synthetic_enhancements: Vec<Enhancement> = [
        ("h2", RemovalStrategy::MeanAblation { mean: 0.125 }),
        ("h6", RemovalStrategy::IdentityCollapse),
        ("h11", RemovalStrategy::MeanAblation { mean: -0.5 }),
        ("h17", RemovalStrategy::IdentityCollapse),
    ]
    .into_iter()
    .map(|(uuid, strategy)| {
        Enhancement::new(
            Payload::OckhamRemoval {
                removal: OckhamRemoval {
                    neuron_uuid: uuid.into(),
                    strategy,
                },
            },
            &ctx,
        )
    })
    .collect();
    let request = RebaseRequest {
        champion: &synthetic,
        enhancements: &synthetic_enhancements,
        corpus_identity: CORPUS,
        max_candidates: 0,
    };
    let legacy = rebase_with_sorter(&request, legacy_sort_synapses_canonically).unwrap();
    let core = rebase_with_sorter(&request, sort_synapses_canonically).unwrap();
    assert_outcomes_identical(&legacy, &core);
    assert!(
        core.cohort.len() > 1,
        "the synthetic cohort holds only the baseline: {:?}",
        core.reports
    );
}

/// Reverses the canonical order, so no replay can validate.
fn reversed(c: &mut CreatureExport) {
    sort_synapses_canonically(c);
    c.synapses.reverse();
}

#[test]
fn a_divergent_sorter_is_detected_by_the_replay_differential() {
    let champion = fleet_champion();
    let enhancements = enhancements(CORPUS);
    let request = RebaseRequest {
        champion: &champion,
        enhancements: &enhancements,
        corpus_identity: CORPUS,
        max_candidates: 0,
    };
    let production = rebase_with_sorter(&request, sort_synapses_canonically).unwrap();
    let divergent = rebase_with_sorter(&request, reversed).unwrap();
    assert_ne!(production, divergent, "the seam did not reach the replay");

    assert!(matches!(
        production.reports[0].outcome,
        EnhancementOutcome::Applied
    ));
    match &divergent.reports[0].outcome {
        EnhancementOutcome::Incompatible(msg) => {
            assert!(msg.contains("SORT_FAILURE"), "{msg}");
            assert!(msg.contains("synapses not sorted"), "{msg}");
        }
        other => panic!("expected Incompatible, got {other:?}"),
    }
}

/// The CLI path: a real corpus, real files, the in-test scorer.
fn observe_cli() -> (RebaseSummary, CreatureExport) {
    let tmp = tempfile::tempdir().unwrap();
    let training = tmp.path().join("training");
    std::fs::create_dir_all(&training).unwrap();
    let mut bytes = Vec::new();
    for record in 0..32u32 {
        for slot in 0..3 {
            bytes.extend_from_slice(&((record as f32) * 0.05 + slot as f32).to_le_bytes());
        }
    }
    std::fs::write(training.join("corpus.bin"), bytes).unwrap();
    let corpus = corpus_info(&training, &TrainingDataConfig::new(2, 1)).unwrap();

    let champion_path = tmp.path().join("champion.json");
    std::fs::write(&champion_path, creature_to_json(&fleet_champion()).unwrap()).unwrap();
    let bundle = neat_ai_rebase::enhancement::EnhancementBundle::from_enhancements(enhancements(
        &corpus.identity,
    ));
    let bundle_path = tmp.path().join("bundle.json");
    std::fs::write(&bundle_path, serde_json::to_string_pretty(&bundle).unwrap()).unwrap();
    let out = tmp.path().join("out");
    let cli = Cli {
        command: None,
        champion: Some(champion_path),
        enhancements: Some(bundle_path),
        harvest_from: None,
        screen_sample_rate: None,
        screen_held_out: true,
        cohort_scoring: false,
        training_data: Some(training),
        scorer: None,
        output_dir: Some(out.clone()),
        scorer_args: Vec::new(),
        min_improvement: 1e-9,
        max_candidates: 8,
        dry_run: false,
    };
    let code = run_with(&cli, Some(&MseScorer)).unwrap();
    assert_eq!(code, EXIT_IMPROVED);
    let summary: RebaseSummary =
        serde_json::from_str(&std::fs::read_to_string(out.join("rebase.json")).unwrap()).unwrap();
    let published = parse_creature_json(
        &std::fs::read_to_string(out.join("population-candidate.json")).unwrap(),
    )
    .unwrap();
    (summary, published)
}

// Golden literals recorded with the OLD production sorter (NEAT-AI-core
// v0.46.13 bump in place, `creature.rs` still the pre-change body) and left
// unchanged by the swap to core's sorter.
//
// Labels, checksums and applied ids are pinned exactly: the checksums cover
// every synapse in order, so they prove both sorters produced byte-identical
// creatures. Scores are pinned to `SCORE_REL_TOLERANCE` instead of exact bits,
// because they pass through the platform's `f32` maths library (`exp`, `tanh`)
// and the low bits differ between, for example, macOS on aarch64 and Linux on
// x86_64. The ranking order and the winner's label stay exact.
const GOLDEN_LABELS: [&str; 6] = [
    "baseline",
    "bundle",
    "single-00",
    "single-01",
    "single-02",
    "prefix-02",
];
const GOLDEN_CHECKSUMS: [&str; 6] = [
    "0a7a9384163f0f86c7e99be456d800806a2591c1b15d57dd9872a258c415c880",
    "f5a032ea181bbf280c24bd04e486927711ddd6ac207d664a6bddbfb6c3af5369",
    "b81f04979492974bcdef6a5fcffc549a50bf3ade100fb886fed3866c1ffbdd5d",
    "6f48b2bc5d85fb0b7731fe6e054fca2c6d6c0703fcc725f25d4cbaa788f4beac",
    "ef999b450f6138a5fccc258e0499710adea9ff3c0ffd971addc93c8a03779d03",
    "872e71b9b60f9f206e5204f653d3cb2b7eca3e58e335f19fd2dfabb853dde1a9",
];
const ID_REMOVAL: &str = "534fc676009475e6";
const ID_PATCH_1: &str = "49ebb7ca473e05e1";
const ID_PATCH_2: &str = "417bb4f71fbff946";
const GOLDEN_BASELINE_BITS: u64 = 13827709240130783360;
const GOLDEN_RANKED: [(&str, u64); 5] = [
    ("single-00", 4607182418800017403),
    ("prefix-02", 4607182109178217465),
    ("bundle", 4607180645508697602),
    ("single-02", 13827752783090812636),
    ("single-01", 13827782513409279312),
];
const GOLDEN_EMITTED_CHECKSUM: &str =
    "87914de2cd6953cd60618a095a7e9fa60aa0b6d76f62d4fce868cc862cf21f50";

/// Relative tolerance for score goldens; see the note above the goldens.
const SCORE_REL_TOLERANCE: f64 = 1e-6;

fn assert_score_close(actual_bits: u64, golden_bits: u64, what: &str) {
    let actual = f64::from_bits(actual_bits);
    let golden = f64::from_bits(golden_bits);
    let scale = actual.abs().max(golden.abs()).max(f64::MIN_POSITIVE);
    assert!(
        (actual - golden).abs() <= SCORE_REL_TOLERANCE * scale,
        "{what}: score {actual} differs from golden {golden} by more than {SCORE_REL_TOLERANCE} relative"
    );
}

fn assert_ranked_matches_golden(ranked: &[(&str, u64)]) {
    let labels: Vec<&str> = ranked.iter().map(|(l, _)| *l).collect();
    let golden_labels: Vec<&str> = GOLDEN_RANKED.iter().map(|(l, _)| *l).collect();
    assert_eq!(labels, golden_labels, "ranking order");
    for ((label, bits), (_, golden)) in ranked.iter().zip(GOLDEN_RANKED.iter()) {
        assert_score_close(*bits, *golden, label);
    }
}

fn golden_applied_ids() -> Vec<Vec<&'static str>> {
    vec![
        vec![],
        vec![ID_REMOVAL, ID_PATCH_1, ID_PATCH_2],
        vec![ID_REMOVAL],
        vec![ID_PATCH_1],
        vec![ID_PATCH_2],
        vec![ID_REMOVAL, ID_PATCH_1],
    ]
}

#[test]
fn engine_cohort_and_judge_verdict_match_the_recorded_goldens() {
    assert_observed_matches_golden(&observe());
}

fn assert_observed_matches_golden(o: &Observed) {
    assert_eq!(o.labels, GOLDEN_LABELS);
    assert_eq!(o.checksums, GOLDEN_CHECKSUMS);
    assert_eq!(o.applied_ids, golden_applied_ids());
    assert_score_close(o.baseline_bits, GOLDEN_BASELINE_BITS, "baseline");
    let ranked: Vec<(&str, u64)> = o.ranked.iter().map(|(l, b)| (l.as_str(), *b)).collect();
    assert_ranked_matches_golden(&ranked);
    let (winner, winner_bits) = o.winner.as_ref().expect("single-00 wins");
    assert_eq!(winner, "single-00");
    assert_score_close(*winner_bits, GOLDEN_RANKED[0].1, "winner");
}

#[test]
fn cli_replay_matches_the_recorded_goldens_and_its_output_is_a_fixed_point() {
    let (summary, published) = observe_cli();
    assert_eq!(summary.status, "improved");
    let labels: Vec<&str> = summary
        .candidates
        .iter()
        .map(|c| c.label.as_str())
        .collect();
    assert_eq!(labels, GOLDEN_LABELS);
    let sums: Vec<&str> = summary
        .candidates
        .iter()
        .map(|c| c.checksum.as_str())
        .collect();
    assert_eq!(sums, GOLDEN_CHECKSUMS);
    let ids: Vec<Vec<&str>> = summary
        .candidates
        .iter()
        .map(|c| c.applied_ids.iter().map(String::as_str).collect())
        .collect();
    assert_eq!(ids, golden_applied_ids());
    let verdict = summary.verdict.as_ref().expect("scoring ran");
    assert_score_close(
        verdict.baseline.score.to_bits(),
        GOLDEN_BASELINE_BITS,
        "baseline",
    );
    let ranked: Vec<(&str, u64)> = verdict
        .candidates
        .iter()
        .map(|c| (c.label.as_str(), c.result.score.to_bits()))
        .collect();
    assert_ranked_matches_golden(&ranked);
    let winner = verdict.winner.as_ref().expect("single-00 wins");
    assert_eq!(winner.label, "single-00");
    assert_score_close(winner.result.score.to_bits(), GOLDEN_RANKED[0].1, "winner");
    assert_eq!(
        summary.emitted_checksum.as_deref(),
        Some(GOLDEN_EMITTED_CHECKSUM)
    );
    assert_eq!(creature_checksum(&published).unwrap(), GOLDEN_CHECKSUMS[2]);
    assert_resort_is_a_noop(&published, "cli published creature");
}
