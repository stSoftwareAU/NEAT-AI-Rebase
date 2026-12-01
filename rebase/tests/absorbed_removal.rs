//! Replay and bundle regressions for cleanup retaining an orphan as support.

use neat_ai_rebase::{
    adapter::Application,
    creature::validate_source_creature,
    engine::{RebaseRequest, rebase},
    enhancement::{Enhancement, OckhamRemoval, Payload, ProducerContext, RemovalStrategy},
    fixtures::{creature, neuron, synapse},
    ockham,
};
use neat_core::{CreatureExport, compile_creature, creature_to_json, parse_creature_json};

fn parent() -> CreatureExport {
    creature(
        1,
        1,
        vec![
            neuron("hidden", "h_a", 0.0, Some("IDENTITY")),
            neuron("hidden", "h_down", 0.3, Some("TANH")),
            neuron("hidden", "h_later", 0.0, Some("IDENTITY")),
            neuron("output", "output-0", 0.1, Some("IDENTITY")),
        ],
        vec![
            synapse("input-0", "h_a", 1.0),
            synapse("h_a", "h_down", 1.0),
            synapse("h_down", "output-0", 2.0),
            synapse("input-0", "h_later", 1.0),
            synapse("h_later", "output-0", 3.0),
            synapse("input-0", "output-0", 1.0),
        ],
    )
}

fn removal(uuid: &str, mean: f64) -> OckhamRemoval {
    OckhamRemoval {
        neuron_uuid: uuid.into(),
        strategy: RemovalStrategy::MeanAblation { mean },
    }
}

fn applied(target: &CreatureExport, removal: &OckhamRemoval) -> CreatureExport {
    match ockham::apply(removal, target).unwrap() {
        Application::Applied { creature, .. } => *creature,
        Application::AlreadyPresent => panic!("expected a new candidate"),
    }
}

#[test]
fn an_absorbed_hidden_removal_is_present_without_losing_its_support() {
    let original = parent();
    let saved = original.clone();
    validate_source_creature(&original).unwrap();
    let candidate = applied(&original, &removal("h_a", 0.5));
    validate_source_creature(&candidate).unwrap();
    let mut net = compile_creature(&candidate).unwrap();
    for x in [-1.0_f32, 0.0, 1.0] {
        // h_a's mean leaves h_down = tanh(0.3 + 0.5); h_later remains x.
        let expected = 4.0 * f64::from(x) + 2.0 * 0.8_f64.tanh() + 0.1;
        assert!((f64::from(net.activate(&[x], 1)[0]) - expected).abs() < 1e-5);
    }
    assert_eq!(
        ockham::apply(&removal("h_down", 0.2), &candidate),
        Ok(Application::AlreadyPresent),
        "the hidden removal was absorbed, but its support must remain"
    );
    assert_eq!(original, saved);
}

#[test]
fn support_identity_and_reports_survive_serialization_and_repeat_replay() {
    let original = parent();
    let first = ockham::apply(&removal("h_a", 0.5), &original).unwrap();
    assert_eq!(
        first,
        ockham::apply(&removal("h_a", 0.5), &original).unwrap()
    );
    let Application::Applied {
        creature,
        added_uuids,
        removed_uuids,
    } = first
    else {
        panic!("expected a candidate");
    };
    assert_eq!(removed_uuids, ["h_a", "h_down"]);
    let constants: Vec<_> = creature
        .neurons
        .iter()
        .filter(|n| n.neuron_type == "constant")
        .map(|n| n.uuid.clone())
        .collect();
    assert_eq!(added_uuids, constants);
    assert_eq!(constants.len(), 1, "the orphan needs one support constant");
    let round_trip = parse_creature_json(&creature_to_json(&creature).unwrap()).unwrap();
    assert_eq!(*creature, round_trip);
    for uuid in ["h_a", "h_down"] {
        assert!(ockham::is_present(&removal(uuid, 0.5), &round_trip));
        assert_eq!(
            ockham::apply(&removal(uuid, 0.5), &round_trip),
            Ok(Application::AlreadyPresent)
        );
    }
}

#[test]
fn a_genuine_constant_target_is_not_mistaken_for_an_absorbed_hidden_removal() {
    // This graph has no replay provenance: the UUID has always named a constant.
    let target = creature(
        1,
        1,
        vec![
            neuron("constant", "h_down", 1.0, None),
            neuron("output", "output-0", 0.0, Some("IDENTITY")),
        ],
        vec![
            synapse("input-0", "output-0", 1.0),
            synapse("h_down", "output-0", 2.0),
        ],
    );
    validate_source_creature(&target).unwrap();
    let saved = target.clone();
    for strategy in [
        RemovalStrategy::MeanAblation { mean: 0.2 },
        RemovalStrategy::IdentityCollapse,
    ] {
        let r = OckhamRemoval {
            neuron_uuid: "h_down".into(),
            strategy,
        };
        assert!(!ockham::is_present(&r, &target));
        assert!(
            ockham::apply(&r, &target)
                .unwrap_err()
                .to_string()
                .contains("constant, not hidden")
        );
    }
    assert_eq!(target, saved);
}

#[test]
fn a_support_identity_collision_preserves_the_existing_computation() {
    let original = parent();
    let first = applied(&original, &removal("h_a", 0.5));
    let occupied = first
        .neurons
        .iter()
        .find(|n| n.neuron_type == "constant")
        .unwrap()
        .uuid
        .clone();
    // Occupy the previously generated identity with the independent live hidden
    // computation. No dependency on the allocator's naming or hashing scheme.
    let mut collision = original.clone();
    collision
        .neurons
        .iter_mut()
        .find(|n| n.uuid == "h_later")
        .unwrap()
        .uuid = occupied.clone();
    for edge in &mut collision.synapses {
        if edge.from_uuid == "h_later" {
            edge.from_uuid = occupied.clone();
        }
        if edge.to_uuid == "h_later" {
            edge.to_uuid = occupied.clone();
        }
    }
    let candidate = applied(&collision, &removal("h_a", 0.5));
    validate_source_creature(&candidate).unwrap();
    assert!(
        candidate
            .neurons
            .iter()
            .any(|n| n.uuid == occupied && n.neuron_type == "hidden")
    );
    let mut net = compile_creature(&candidate).unwrap();
    for x in [-1.0_f32, 0.0, 1.0] {
        let expected = 4.0 * f64::from(x) + 2.0 * 0.8_f64.tanh() + 0.1;
        assert!((f64::from(net.activate(&[x], 1)[0]) - expected).abs() < 1e-5);
    }
    assert_eq!(candidate, applied(&collision, &removal("h_a", 0.5)));
    assert_eq!(
        ockham::apply(&removal("h_down", 0.2), &candidate),
        Ok(Application::AlreadyPresent)
    );
}

#[test]
fn a_bundle_continues_to_a_later_removal_after_an_absorbed_member() {
    let original = parent();
    let saved = original.clone();
    let context = ProducerContext {
        producer: "neat-ai-ockham/test".into(),
        base_checksum: "base".into(),
        base_score: 0.5,
        improved_score: 0.6,
        corpus_identity: "corpus".into(),
        input_count: 1,
        output_count: 1,
    };
    let enhancements: Vec<_> = [("h_a", 0.5), ("h_down", 0.2), ("h_later", 0.25)]
        .into_iter()
        .map(|(uuid, mean)| {
            Enhancement::new(
                Payload::OckhamRemoval {
                    removal: removal(uuid, mean),
                },
                &context,
            )
        })
        .collect();
    let out = rebase(&RebaseRequest {
        champion: &original,
        enhancements: &enhancements,
        corpus_identity: "corpus",
        max_candidates: 0,
    })
    .unwrap();
    assert!(
        out.combination_failures.is_empty(),
        "{:?}",
        out.combination_failures
    );
    let bundle = out
        .cohort
        .iter()
        .find(|c| c.label == "bundle")
        .expect("full bundle");
    assert_eq!(
        bundle.applied_ids,
        [
            enhancements[0].meta.id.clone(),
            enhancements[2].meta.id.clone()
        ]
    );
    let mut net = compile_creature(&bundle.creature).unwrap();
    for x in [-1.0_f32, 0.0, 1.0] {
        // The later independent mean removal adds 3 * 0.25 to the output bias.
        let expected = f64::from(x) + 2.0 * 0.8_f64.tanh() + 0.75 + 0.1;
        assert!((f64::from(net.activate(&[x], 1)[0]) - expected).abs() < 1e-5);
    }
    assert_eq!(original, saved);
}
