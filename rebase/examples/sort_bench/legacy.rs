//! The pre-change canonical synapse sorter kept verbatim for issue #164 as the
//! differential reference, plus deterministic synthetic creature fixtures.
//!
//! Shared by `examples/sort_bench/main.rs` and
//! `tests/canonical_sort_differential.rs`, which each compile this file as
//! their own module. Nothing here depends on the production sorter, so the
//! fixtures are identical whichever implementation `neat_ai_rebase` forwards to.

use std::collections::{HashMap, HashSet};

use neat_ai_rebase::fixtures::{neuron, synapse};
use neat_core::{CreatureExport, parse_synapse_type};

/// The pre-change `neat_ai_rebase::creature::sort_synapses_canonically`,
/// copied verbatim (Issue #164).
///
/// Kept only for the issue #164 differential tests and benchmark; production
/// now forwards to NEAT-AI-core's sorter.
pub fn legacy_sort_synapses_canonically(creature: &mut CreatureExport) {
    let mut index: HashMap<String, usize> =
        HashMap::with_capacity(creature.input + creature.neurons.len());
    for i in 0..creature.input {
        index.insert(format!("input-{i}"), i);
    }
    for (j, neuron) in creature.neurons.iter().enumerate() {
        index.insert(neuron.uuid.clone(), creature.input + j);
    }
    let resolve = |uuid: &str| index.get(uuid).copied().unwrap_or(usize::MAX);
    creature.synapses.sort_by_key(|s| {
        (
            resolve(&s.from_uuid),
            resolve(&s.to_uuid),
            parse_synapse_type(s.synapse_type.as_deref()) as u8,
        )
    });
}

/// A small seeded xorshift64* generator; no `rand` dependency.
#[allow(dead_code)] // Fixture helper; each consumer uses a different subset.
pub struct Rng(u64);

#[allow(dead_code)] // Fixture helper; each consumer uses a different subset.
impl Rng {
    /// Seed through one splitmix64 step so seed 0 is usable.
    pub fn new(seed: u64) -> Self {
        let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        Self(if z == 0 { 0x2545_F491_4F6C_DD1D } else { z })
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Uniform-ish value in `0..bound` (`bound > 0`).
    pub fn below(&mut self, bound: usize) -> usize {
        (self.next_u64() % bound as u64) as usize
    }

    /// In-place Fisher-Yates shuffle.
    pub fn shuffle<T>(&mut self, v: &mut [T]) {
        for i in (1..v.len()).rev() {
            v.swap(i, self.below(i + 1));
        }
    }
}

/// How the synapse list of a synthetic creature is laid out.
#[allow(dead_code)] // Fixture helper; each consumer uses a different subset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    /// Already canonical.
    Sorted,
    /// A canonical base with a ~7% unsorted tail appended, as a graft or a
    /// prune leaves it.
    Appended,
    /// A seeded shuffle.
    Random,
}

#[allow(dead_code)] // Fixture helper; each consumer uses a different subset.
impl Order {
    pub const ALL: [Order; 3] = [Order::Sorted, Order::Appended, Order::Random];

    pub fn label(self) -> &'static str {
        match self {
            Order::Sorted => "sorted",
            Order::Appended => "appended",
            Order::Random => "random",
        }
    }
}

/// A deterministic synthetic forward-only creature with `n_synapses` unique
/// `(from, to)` synapses, laid out per `order`.
///
/// Inputs `input-i`, hidden `h{j}` and outputs `output-k` (outputs last). The
/// first synapses written are a spine (each hidden neuron gets an input and a
/// successor), so once `n_synapses` is a few multiples of `sqrt(n)` the
/// creature passes `validate_creature`; very small counts are only valid-ish.
#[allow(dead_code)] // Fixture helper; each consumer uses a different subset.
pub fn synthetic_creature(n_synapses: usize, order: Order, seed: u64) -> CreatureExport {
    let root = (n_synapses as f64).sqrt() as usize;
    let ni = (root / 2 + 1).max(3);
    let nh = (2 * root).max(4);
    let no = (root / 8).max(2);
    let mut rng = Rng::new(seed ^ (n_synapses as u64).wrapping_mul(0x1000_0000_01B3));

    let mut neurons = Vec::with_capacity(nh + no);
    for j in 0..nh {
        neurons.push(neuron("hidden", &format!("h{j}"), 0.0, Some("IDENTITY")));
    }
    for k in 0..no {
        neurons.push(neuron(
            "output",
            &format!("output-{k}"),
            0.0,
            Some("IDENTITY"),
        ));
    }
    let name = |g: usize| -> String {
        // Global index: inputs first, then neurons in list order.
        if g < ni {
            format!("input-{g}")
        } else if g - ni < nh {
            format!("h{}", g - ni)
        } else {
            format!("output-{}", g - ni - nh)
        }
    };

    let mut seen: HashSet<(usize, usize)> = HashSet::with_capacity(n_synapses);
    let mut edges: Vec<(usize, usize)> = Vec::with_capacity(n_synapses);
    let mut push = |from: usize, to: usize, edges: &mut Vec<(usize, usize)>| {
        if edges.len() < n_synapses && seen.insert((from, to)) {
            edges.push((from, to));
        }
    };
    // The spine.
    for j in 0..nh {
        push(j % ni, ni + j, &mut edges);
        let succ = if j + 1 < nh { ni + j + 1 } else { ni + nh };
        push(ni + j, succ, &mut edges);
    }
    for k in 0..no {
        push(ni + nh - 1, ni + nh + k, &mut edges);
    }
    // Random forward edges up to the requested count.
    let total = ni + nh + no;
    let mut guard = 0usize;
    while edges.len() < n_synapses {
        guard += 1;
        assert!(guard < 200 * n_synapses + 10_000, "edge space exhausted");
        let to = ni + rng.below(nh + no);
        let from = rng.below(to);
        debug_assert!(from < to && to < total);
        push(from, to, &mut edges);
    }

    let to_synapse = |rng: &mut Rng, (f, t): (usize, usize)| {
        let w = (rng.below(2001) as f64 - 1000.0) / 2000.0;
        synapse(&name(f), &name(t), w)
    };
    let mut synapses: Vec<_> = edges.iter().map(|&e| to_synapse(&mut rng, e)).collect();

    let mut creature = CreatureExport {
        input: ni,
        output: no,
        neurons,
        synapses: Vec::new(),
        semantic_version: Some("4.0.0".into()),
        forward_only: true,
        memetic: None,
    };
    match order {
        Order::Random => rng.shuffle(&mut synapses),
        Order::Sorted | Order::Appended => {
            let tail_len = if order == Order::Appended {
                (n_synapses / 14).max(usize::from(n_synapses > 1))
            } else {
                0
            };
            let tail_len = tail_len.min(synapses.len());
            // The tail is a random subset; the base is sorted without it.
            rng.shuffle(&mut synapses);
            let tail = synapses.split_off(synapses.len() - tail_len);
            creature.synapses = synapses;
            legacy_sort_synapses_canonically(&mut creature);
            synapses = std::mem::take(&mut creature.synapses);
            synapses.extend(tail);
        }
    }
    creature.synapses = synapses;
    creature
}
