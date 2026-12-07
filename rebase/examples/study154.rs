//! Materialise seeded public replay cohorts for the scorer comparison.
use neat_ai_rebase::{
    Enhancement, Patch, Payload, ProducerContext, RebaseRequest, rebase,
    fixtures::{creature, neuron, synapse},
    patch::{Node, Provenance},
    scorer::stage,
};
use std::{fs, path::Path};

fn main() {
    let root = std::env::args().nth(1).unwrap();
    for (case, width, patches, cap, squash) in [
        ("small", 8, 2, 8, "TANH"),
        ("capped", 128, 16, 8, "TANH"),
        ("larger", 128, 16, 32, "TANH"),
        ("fallback", 8, 2, 8, "MEAN"),
    ] {
        let mut neurons = Vec::new();
        let mut edges = Vec::new();
        for n in 0..width {
            let id = format!("hidden-{n}");
            neurons.push(neuron("hidden", &id, n as f64 / 256.0, Some(squash)));
            edges.push(synapse("input-0", &id, 0.25));
            edges.push(synapse("input-1", &id, 0.5));
            edges.push(synapse(&id, "output-0", 0.25 / width as f64));
        }
        neurons.push(neuron("output", "output-0", 0.0, Some("IDENTITY")));
        let champion = creature(2, 1, neurons, edges);
        let ctx = ProducerContext {
            producer: "synthetic".into(), base_checksum: "fixture".into(),
            base_score: 0.0, improved_score: 0.1, corpus_identity: "study154".into(),
            input_count: 2, output_count: 1,
        };
        let enhancements: Vec<_> = (0..patches).map(|i| {
            let patch = Patch::new(0, Node::stump(i % 2, i as f32 / 32.0, 0.01, 0.025), Provenance::default());
            Enhancement::new(Payload::ForestPatch { patch }, &ctx)
        }).collect();
        let outcome = rebase(&RebaseRequest {champion: &champion, enhancements: &enhancements,
            corpus_identity: &ctx.corpus_identity, max_candidates: cap}).unwrap();
        let dir = Path::new(&root).join(case);
        fs::create_dir_all(&dir).unwrap();
        assert!(outcome.cohort.len() > patches.min(cap));
        stage(&outcome, &dir).unwrap();
        fs::write(dir.with_extension("sha256"), outcome.champion_checksum).unwrap();
    }
}