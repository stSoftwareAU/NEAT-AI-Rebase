//! Mixed old/new producer artefacts and replay compatibility (Issue #144).
//!
//! Core's canonical `compact_creature` now rewrites champions, and Rebase's
//! Ockham cleanup delegates to core's `PostPrune` mode. These tests prove the
//! two sides still agree: an enhancement filed against an uncompacted ancestor
//! replays onto a champion core has since compacted, and what the replay
//! produces is already at core's cleanup fixed point.

use neat_ai_rebase::Application;
use neat_ai_rebase::creature::validate_source_creature;
use neat_ai_rebase::enhancement::{OckhamRemoval, RemovalStrategy};
use neat_ai_rebase::fixtures::{creature, neuron, synapse};
use neat_ai_rebase::forest;
use neat_ai_rebase::ockham;
use neat_ai_rebase::patch::{Node, Patch, Provenance};
use neat_core::{
    CompactMode, CompactOptions, CompactOutcome, CreatureExport, compact_creature, creature_to_json,
};

/// A champion carrying a removable hidden neuron (`h_keep`) and structure
/// core's Safe compaction rewrites: a dead hidden branch (`h_dead`, which
/// feeds nothing) and a zero-weight synapse. `h_keep` uses a non-IDENTITY
/// squash (TANH) because core's identity folds would otherwise remove an
/// IDENTITY relay itself, leaving nothing for the removal to replay onto.
fn uncompacted_champion() -> CreatureExport {
    creature(
        2,
        1,
        vec![
            neuron("hidden", "h_keep", 0.0, Some("TANH")),
            neuron("hidden", "h_dead", 0.0, Some("IDENTITY")),
            neuron("output", "output-0", 0.0, Some("IDENTITY")),
        ],
        vec![
            synapse("input-0", "h_keep", 1.0),
            synapse("input-1", "h_dead", 0.5),
            synapse("input-1", "output-0", 0.0),
            synapse("h_keep", "output-0", 1.5),
        ],
    )
}

fn safe_compact(c: &CreatureExport) -> (CreatureExport, Vec<String>) {
    let report = compact_creature(
        c,
        &CompactOptions {
            mode: CompactMode::Safe,
            feedback_loop: false,
        },
    )
    .expect("the fixture must compact");
    assert_eq!(report.outcome, CompactOutcome::Changed);
    let removed = report
        .steps
        .iter()
        .flat_map(|s| s.removed_neurons.clone())
        .collect();
    (report.creature, removed)
}

fn removal(uuid: &str) -> OckhamRemoval {
    OckhamRemoval {
        neuron_uuid: uuid.into(),
        strategy: RemovalStrategy::MeanAblation { mean: 0.5 },
    }
}

fn carries(c: &CreatureExport, uuid: &str) -> bool {
    c.neurons.iter().any(|n| n.uuid == uuid)
}

fn applied(application: Application) -> CreatureExport {
    match application {
        Application::Applied { creature, .. } => *creature,
        Application::AlreadyPresent => panic!("expected the enhancement to apply"),
    }
}

#[test]
fn an_old_removal_replays_onto_a_core_compacted_champion() {
    let (compacted, _) = safe_compact(&uncompacted_champion());
    assert!(carries(&compacted, "h_keep"), "the target must survive");

    let r = removal("h_keep");
    let out = applied(ockham::apply(&r, &compacted).unwrap());
    validate_source_creature(&out).unwrap();
    assert!(!carries(&out, "h_keep"));

    assert_eq!(
        ockham::apply(&r, &out).unwrap(),
        Application::AlreadyPresent,
        "replaying the same removal again is idempotent"
    );
}

#[test]
fn a_neuron_core_compaction_already_removed_is_already_incorporated() {
    let (compacted, removed) = safe_compact(&uncompacted_champion());
    assert!(
        removed.iter().any(|u| u == "h_dead"),
        "core's Safe compaction should drop the dead branch: {removed:?}"
    );
    assert!(!carries(&compacted, "h_dead"));
    assert_eq!(
        ockham::apply(&removal("h_dead"), &compacted).unwrap(),
        Application::AlreadyPresent
    );
}

#[test]
fn a_replayed_removal_is_deterministic_and_already_compact() {
    let (compacted, _) = safe_compact(&uncompacted_champion());
    let r = removal("h_keep");
    let first = applied(ockham::apply(&r, &compacted).unwrap());
    let second = applied(ockham::apply(&r, &compacted).unwrap());
    assert_eq!(
        creature_to_json(&first).unwrap(),
        creature_to_json(&second).unwrap(),
        "the same replay from the same champion must be byte-identical"
    );

    let report = compact_creature(
        &first,
        &CompactOptions {
            mode: CompactMode::PostPrune,
            feedback_loop: false,
        },
    )
    .unwrap();
    assert_eq!(
        report.outcome,
        CompactOutcome::NoOp,
        "the replay must already sit at core's cleanup fixed point: {:?}",
        report.steps
    );
}

#[test]
fn a_forest_patch_replays_onto_a_core_compacted_champion() {
    let (compacted, _) = safe_compact(&uncompacted_champion());
    let patch = Patch::new(0, Node::stump(1, 0.5, 0.0, 0.25), Provenance::default());

    let out = applied(forest::apply(&patch, &compacted).unwrap());
    validate_source_creature(&out).unwrap();
    assert!(carries(&out, "h_keep"), "the champion's own work survives");

    assert_eq!(
        forest::apply(&patch, &out).unwrap(),
        Application::AlreadyPresent,
        "re-applying the same patch is idempotent"
    );
}
