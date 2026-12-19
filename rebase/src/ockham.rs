//! The NEAT-AI-Ockham removal adapter (Issue #3).
//!
//! Ockham proves that a piece of structure no longer earns its keep. What it
//! proved is not "this creature is better" but "removing neuron `u` this way
//! is better", and that is what replays here — onto whatever champion the fleet
//! has reached.
//!
//! ## Idempotence
//!
//! A removal is identified by the neuron UUID, and the UUID is the whole story:
//! if it is already gone from the champion, the enhancement is **already
//! incorporated**, whether it got there through Rebase, through Ockham's own
//! re-entry path, or through the fleet independently pruning it. That is a
//! clean [`Application::AlreadyPresent`], never an error and never a retry.
//! When this adapter observes core replacing a hidden neuron with constant
//! support, it gives the support a fresh deterministic UUID (Issue #147). The
//! hidden UUID is then absent without losing the support's contribution. An
//! incoming constant with no observed transition is still refused; its history
//! cannot be inferred from the UUID or from a bias of 1.
//!
//! ## The two strategies
//!
//! [`RemovalStrategy::MeanAblation`] replaces the neuron's downstream
//! contribution with its measured mean post-activation — `bias_j += mean_i ·
//! w_ij` for each outgoing synapse — and then runs core's post-prune cleanup
//! (Issue #144: `compact_creature`, `PostPrune`) over whatever that left dead.
//! Before that cleanup, core's exact zero-weight pruning (Issue #150) removes
//! any redundant exact-zero synapse the champion already carried.
//! Dead structure is removed and an orphaned hidden neuron is folded into
//! constant support rather than downstream biases; if core refuses, the replay
//! fails closed. Deliberately approximate; the mean is the producer's
//! measurement on *its* opening creature.
//!
//! [`RemovalStrategy::IdentityCollapse`] is exact: a hidden IDENTITY neuron `y`
//! between `x` and `z` folds as `bias_z += bias_y · b` and `x → z` with weight
//! `a · b`, merging into a parallel synapse where one exists. Core refuses a
//! collapse whose bypass would be an exact zero (an underflowing or signed-zero
//! product) or would cancel a parallel edge to exactly zero (neat-core #909);
//! Rebase fails closed on that refusal. A completed collapse runs the same
//! exact zero-weight pruning and core post-prune cleanup afterwards.
//!
//! The strategy is part of the enhancement because the two produce different
//! creatures. Rebase reproduces the one that was accepted, or refuses; it never
//! substitutes the other.
//!
//! ## What is deliberately not reproduced
//!
//! Ockham refuses to *emit* an IDENTITY collapse that raises growth units,
//! because a pruner proposing to grow is proposing the wrong thing. Replay does
//! not apply that heuristic: the transformation was already judged worth
//! scoring, and on a new champion the authoritative scorer — which prices
//! complexity itself — is the one entitled to that opinion. Rebase constructs
//! the candidate and lets the verdict decide.
//!
//! Preconditions that are about *safety* rather than taste are all kept: typed
//! synapses, aggregate neighbours, unknown squashes and self-loops fail closed,
//! both at the removed neuron and at every hidden neuron the removal leaves
//! without an inward synapse. Every edit first goes through core's exact
//! zero-weight pruning (Issue #150), which runs over the whole edited creature,
//! so a redundant exact-zero synapse the champion already carried is removed
//! too (core's rule decides which zeros are redundant). A non-finite weight
//! fails closed. Rebase checks the orphan cases before calling core's cleanup,
//! and calls that cleanup only when there is something to clean. When it does
//! run, core also canonicalises constant support over the whole champion
//! (bias 1, at most three constants); see `docs/enhancement-format.md`.

use std::collections::{HashMap, HashSet};
use std::fmt;

use sha2::{Digest, Sha256};

use neat_core::{
    CompactMode, CompactOptions, CreatureExport, NeuronExport, SquashType, SynapseExport,
    apply_squash, compact_creature, parse_squash_name,
};

use crate::adapter::Application;
use crate::compat::Incompatibility;
use crate::creature::{sort_synapses_canonically, validate_creature};
use crate::enhancement::{OckhamRemoval, RemovalStrategy};

/// Why a replay could not reproduce the transformation safely.
#[derive(Debug, Clone, PartialEq)]
enum Refusal {
    NotHidden {
        uuid: String,
        neuron_type: String,
    },
    NonFiniteMean(f64),
    AggregateNeuron {
        uuid: String,
        squash: String,
    },
    NotIdentity {
        uuid: String,
        squash: String,
    },
    TypedSynapse {
        from: String,
        to: String,
        role: String,
    },
    AggregateTarget {
        uuid: String,
        squash: String,
    },
    UnknownSquash {
        uuid: String,
        squash: String,
    },
    SelfLoop {
        uuid: String,
    },
    UnknownNeuron(String),
    Invalid(String),
    Cleanup(String),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotHidden { uuid, neuron_type } => {
                write!(
                    f,
                    "`{uuid}` is {neuron_type}, not hidden; only hidden neurons are removal targets"
                )
            }
            Self::NonFiniteMean(m) => write!(f, "recorded mean {m} is not finite"),
            Self::AggregateNeuron { uuid, squash } => {
                write!(
                    f,
                    "`{uuid}` squash `{squash}` is aggregate; its removal is not a bias fold"
                )
            }
            Self::NotIdentity { uuid, squash } => write!(
                f,
                "`{uuid}` squash `{squash}` is not IDENTITY, so the recorded identityCollapse cannot be reproduced"
            ),
            Self::TypedSynapse { from, to, role } => {
                write!(
                    f,
                    "typed synapse `{from}`->`{to}` ({role}) is incident to the transform"
                )
            }
            Self::AggregateTarget { uuid, squash } => {
                write!(
                    f,
                    "downstream `{uuid}` (`{squash}`) is aggregate; a bias fold is not a sum there"
                )
            }
            Self::UnknownSquash { uuid, squash } => {
                write!(f, "`{uuid}` squash `{squash}` is unknown")
            }
            Self::SelfLoop { uuid } => {
                write!(f, "the collapse would connect `{uuid}` to itself")
            }
            Self::UnknownNeuron(u) => write!(f, "no neuron `{u}`"),
            Self::Invalid(m) => write!(f, "candidate failed validation: {m}"),
            Self::Cleanup(m) => write!(f, "core cleanup refused the candidate: {m}"),
        }
    }
}

impl From<Refusal> for Incompatibility {
    fn from(r: Refusal) -> Self {
        Self::Precondition(r.to_string())
    }
}

/// `true` when `target` already has this removal — that is, when the neuron is
/// already absent.
pub fn is_present(removal: &OckhamRemoval, target: &CreatureExport) -> bool {
    !target.neurons.iter().any(|n| n.uuid == removal.neuron_uuid)
}

/// Replay `removal` onto a clone of `target`.
///
/// # Errors
///
/// [`Incompatibility::Precondition`] when the recorded transformation cannot be
/// reproduced safely on this champion. Nothing partial escapes.
pub fn apply(
    removal: &OckhamRemoval,
    target: &CreatureExport,
) -> Result<Application, Incompatibility> {
    apply_with_sorter(removal, target, sort_synapses_canonically)
}

/// [`apply`] with the canonical synapse sorter supplied explicitly.
///
/// Production ([`apply`]) passes [`crate::creature::sort_synapses_canonically`].
/// This exists so Issue #164's differential can replay the pre-change sorter on
/// identical inputs. A sorter that does not leave the synapses in canonical
/// order makes `validate_creature` refuse the replay.
///
/// # Errors
///
/// [`Incompatibility::Precondition`] when the recorded transformation cannot be
/// reproduced safely on this champion. Nothing partial escapes.
pub fn apply_with_sorter(
    removal: &OckhamRemoval,
    target: &CreatureExport,
    sort: fn(&mut CreatureExport),
) -> Result<Application, Incompatibility> {
    if is_present(removal, target) {
        return Ok(Application::AlreadyPresent);
    }
    let (mut creature, mut removed_uuids) = match removal.strategy {
        RemovalStrategy::MeanAblation { mean } => {
            ablate_mean(target, &removal.neuron_uuid, mean, sort)?
        }
        RemovalStrategy::IdentityCollapse => collapse_identity(target, &removal.neuron_uuid, sort)?,
    };
    let added_uuids = retire_folded_hidden_ids(target, &mut creature, &mut removed_uuids);
    validate_creature(&creature).map_err(|e| Refusal::Invalid(e.to_string()))?;
    Ok(Application::Applied {
        creature: Box::new(creature),
        added_uuids,
        removed_uuids,
    })
}

/// A core-created support constant must not keep the identity of the hidden
/// computation it replaced. Otherwise a later removal of that hidden UUID is
/// mistaken for a request to remove a genuine constant. Only an observed type
/// transition during this replay proves that distinction; an arbitrary constant
/// on an incoming champion still fails the normal NotHidden precondition.
///
/// This is adapter identity bookkeeping, not another cleanup: core exclusively
/// decides what folds. Biases, weights, neuron order and edge order stay intact.
fn retire_folded_hidden_ids(
    before: &CreatureExport,
    after: &mut CreatureExport,
    removed: &mut Vec<String>,
) -> Vec<String> {
    let hidden: HashSet<&str> = before
        .neurons
        .iter()
        .filter(|n| n.neuron_type == "hidden")
        .map(|n| n.uuid.as_str())
        .collect();
    // Reserve even IDs removed by cleanup: no retired removal may accidentally
    // start referring to a new support neuron from this same application.
    let mut used: HashSet<String> = before
        .neurons
        .iter()
        .chain(&after.neurons)
        .map(|n| n.uuid.clone())
        .collect();
    let mut added = Vec::new();
    let mut replacements = HashMap::new();
    for neuron in &mut after.neurons {
        if neuron.neuron_type != "constant" || !hidden.contains(neuron.uuid.as_str()) {
            continue;
        }
        let old = neuron.uuid.clone();
        let stem = format!("rebase-support-{:x}", Sha256::digest(old.as_bytes()));
        let mut fresh = stem.clone();
        let mut suffix = 0_u64;
        while !used.insert(fresh.clone()) {
            suffix += 1;
            fresh = format!("{stem}-{suffix}");
        }
        neuron.uuid = fresh.clone();
        replacements.insert(old.clone(), fresh.clone());
        if !removed.contains(&old) {
            removed.push(old);
        }
        added.push(fresh);
    }
    for synapse in &mut after.synapses {
        if let Some(fresh) = replacements.get(&synapse.from_uuid) {
            synapse.from_uuid = fresh.clone();
        }
        if let Some(fresh) = replacements.get(&synapse.to_uuid) {
            synapse.to_uuid = fresh.clone();
        }
    }
    added
}

/// Mean-activation ablation: `bias_j += mean · w_ij`, then cascade cleanup.
fn ablate_mean(
    target: &CreatureExport,
    uuid: &str,
    mean: f64,
    sort: fn(&mut CreatureExport),
) -> Result<(CreatureExport, Vec<String>), Refusal> {
    if !mean.is_finite() {
        return Err(Refusal::NonFiniteMean(mean));
    }
    let requested =
        neuron_by_uuid(target, uuid).ok_or_else(|| Refusal::UnknownNeuron(uuid.into()))?;
    if requested.neuron_type != "hidden" {
        return Err(Refusal::NotHidden {
            uuid: uuid.into(),
            neuron_type: requested.neuron_type.clone(),
        });
    }
    if squash_of(requested)?.is_aggregate() {
        return Err(Refusal::AggregateNeuron {
            uuid: uuid.into(),
            squash: squash_name(requested),
        });
    }

    let outgoing = synapses_from(target, uuid);
    for syn in &outgoing {
        require_ordinary(syn)?;
        let downstream = neuron_by_uuid(target, &syn.to_uuid)
            .ok_or_else(|| Refusal::UnknownNeuron(syn.to_uuid.clone()))?;
        reject_aggregate(downstream)?;
    }
    for syn in &synapses_to(target, uuid) {
        require_ordinary(syn)?;
    }

    let mut working = neat_core::ablate_mean_target(target, uuid, mean)
        .map_err(|error| Refusal::Invalid(error.to_string()))?;
    let mut removed = vec![uuid.to_string()];
    cleanup_cascade(&mut working, &mut removed)?;
    sort(&mut working);
    validate_creature(&working).map_err(|e| Refusal::Invalid(e.to_string()))?;
    Ok((working, removed))
}

/// Exact IDENTITY collapse: fold the bias downstream and bypass `x → y → z`.
fn collapse_identity(
    target: &CreatureExport,
    uuid: &str,
    sort: fn(&mut CreatureExport),
) -> Result<(CreatureExport, Vec<String>), Refusal> {
    let neuron = neuron_by_uuid(target, uuid).ok_or_else(|| Refusal::UnknownNeuron(uuid.into()))?;
    if neuron.neuron_type != "hidden" {
        return Err(Refusal::NotHidden {
            uuid: uuid.into(),
            neuron_type: neuron.neuron_type.clone(),
        });
    }
    if squash_of(neuron)? != SquashType::Identity {
        return Err(Refusal::NotIdentity {
            uuid: uuid.into(),
            squash: squash_name(neuron),
        });
    }

    let incoming = synapses_to(target, uuid);
    let outgoing = synapses_from(target, uuid);
    for syn in incoming.iter().chain(&outgoing) {
        require_ordinary(syn)?;
    }
    for syn in &outgoing {
        let downstream = neuron_by_uuid(target, &syn.to_uuid)
            .ok_or_else(|| Refusal::UnknownNeuron(syn.to_uuid.clone()))?;
        reject_aggregate(downstream)?;
        for src in &incoming {
            if src.from_uuid == syn.to_uuid {
                return Err(Refusal::SelfLoop {
                    uuid: src.from_uuid.clone(),
                });
            }
        }
    }

    let collapsed =
        neat_core::collapse_identity_target(target, uuid).map_err(|error| match error {
            neat_core::IdentityTargetError::TypedParallel {
                from_uuid,
                to_uuid,
                role,
            } => Refusal::TypedSynapse {
                from: from_uuid,
                to: to_uuid,
                role,
            },
            other => Refusal::Invalid(other.to_string()),
        })?;
    let mut working = collapsed.creature;
    let mut removed = vec![uuid.to_string()];
    cleanup_cascade(&mut working, &mut removed)?;
    sort(&mut working);
    validate_creature(&working).map_err(|e| Refusal::Invalid(e.to_string()))?;
    Ok((working, removed))
}

#[cfg(test)]
thread_local! {
    /// Issue #150 work count: how many times this thread ran core's exact
    /// zero-weight pruning. Tests use it to prove the pruning runs once per
    /// completed edit, never once per edge.
    static ZERO_PRUNE_RUNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many times this thread has run core's exact zero-weight pruning.
#[cfg(test)]
pub(crate) fn zero_prune_runs() -> usize {
    ZERO_PRUNE_RUNS.with(std::cell::Cell::get)
}

/// Finalise a completed structural edit: core's exact zero-weight pruning
/// (Issue #150), then core's [`CompactMode::PostPrune`] cleanup (Issue #144).
///
/// The edit itself never manufactures an exact zero: core refuses an IDENTITY
/// collapse whose bypass would be zero or would cancel a parallel edge to
/// zero (neat-core #909), and Rebase fails closed on that. The champion may
/// still carry redundant exact-zero synapses. Rebase runs
/// `neat_core::prune_zero_weight_synapses` first, so core alone decides which
/// zeros are redundant and which a role still needs; no epsilon or rounding is
/// applied here, and a tiny non-zero weight is kept for the scorer to judge. A
/// non-finite weight fails closed with [`Refusal::Invalid`]; it is never
/// silently dropped. A neuron the pruning strands is then handled by the
/// cleanup below, and reported in `removed`.
///
/// Rebase then walks the cleanup the removal implies on a scratch copy
/// ([`require_cleanup_replayable`]) and keeps the old cascade's refusals: an
/// orphaned hidden neuron that is aggregate, has a typed outward synapse, or
/// feeds an aggregate neuron fails closed before core is called. When the
/// removal left nothing dead or orphaned, `compact_creature` is not called, so
/// the rest of the champion (its constants included) is returned untouched,
/// apart from redundant exact-zero synapses.
///
/// Core's zero-weight pruning runs first, over the whole edited creature, so a
/// redundant exact-zero synapse the champion already carried is removed too
/// (core's rule decides which zeros are redundant).
///
/// Otherwise core removes the dead structure and folds each orphaned hidden
/// neuron into constant support with rescaled outward weights. Core's cleanup
/// also canonicalises constant support over the whole champion: every
/// constant is rescaled to bias 1 (its outward weights absorb the old bias),
/// redundant constants are merged down to core's cap, and merged constants are
/// reported in `removed`. Every neuron core removes is appended to `removed`,
/// in order, without duplicates. If core refuses the candidate, the replay
/// fails closed with [`Refusal::Cleanup`].
fn cleanup_cascade(working: &mut CreatureExport, removed: &mut Vec<String>) -> Result<(), Refusal> {
    #[cfg(test)]
    ZERO_PRUNE_RUNS.with(|runs| runs.set(runs.get() + 1));
    let pruned = neat_core::prune_zero_weight_synapses(working);
    if pruned.repaired_non_finite > 0 {
        return Err(Refusal::Invalid(format!(
            "the edit produced {} non-finite synapse weight(s)",
            pruned.repaired_non_finite
        )));
    }
    if pruned.removed_zero_synapses > 0 {
        *working = pruned.creature;
    }
    if !require_cleanup_replayable(working)? {
        return Ok(());
    }
    let options = CompactOptions {
        mode: CompactMode::PostPrune,
        feedback_loop: false,
    };
    let report =
        compact_creature(working, &options).map_err(|e| Refusal::Cleanup(e.to_string()))?;
    for step in &report.steps {
        for uuid in &step.removed_neurons {
            if !removed.contains(uuid) {
                removed.push(uuid.clone());
            }
        }
    }
    *working = report.creature;
    Ok(())
}

/// Walk, on a scratch copy, the dead-structure and orphan cleanup the removal
/// implies, to a fixed point, and refuse what Rebase has always refused.
///
/// A hidden neuron left without an inward synapse becomes a constant; Rebase
/// refuses to fold it when it is aggregate, when its constant value is not
/// finite, when one of its outward synapses is typed, or when it feeds an
/// aggregate neuron. Returns whether there is anything for core to clean.
/// The scratch copy is discarded: the cleanup itself is core's.
fn require_cleanup_replayable(working: &CreatureExport) -> Result<bool, Refusal> {
    let mut scratch = working.clone();
    let mut has_work = false;
    loop {
        let dead = scratch.neurons.iter().find_map(|n| {
            (n.neuron_type != "output" && !scratch.synapses.iter().any(|s| s.from_uuid == n.uuid))
                .then(|| n.uuid.clone())
        });
        if let Some(uuid) = dead {
            remove_neuron(&mut scratch, &uuid);
            has_work = true;
            continue;
        }
        let orphan = scratch.neurons.iter().find_map(|n| {
            (n.neuron_type == "hidden" && !scratch.synapses.iter().any(|s| s.to_uuid == n.uuid))
                .then(|| n.clone())
        });
        let Some(neuron) = orphan else {
            return Ok(has_work);
        };
        let squash = squash_of(&neuron)?;
        if squash.is_aggregate() {
            return Err(Refusal::AggregateNeuron {
                uuid: neuron.uuid.clone(),
                squash: squash_name(&neuron),
            });
        }
        if !apply_squash(squash, neuron.bias as f32).is_finite() {
            return Err(Refusal::UnknownSquash {
                uuid: neuron.uuid.clone(),
                squash: squash_name(&neuron),
            });
        }
        for syn in &synapses_from(&scratch, &neuron.uuid) {
            require_ordinary(syn)?;
            let downstream = neuron_by_uuid(&scratch, &syn.to_uuid)
                .ok_or_else(|| Refusal::UnknownNeuron(syn.to_uuid.clone()))?;
            reject_aggregate(downstream)?;
        }
        remove_neuron(&mut scratch, &neuron.uuid);
        has_work = true;
    }
}

fn remove_neuron(working: &mut CreatureExport, uuid: &str) {
    working.neurons.retain(|n| n.uuid != uuid);
    working
        .synapses
        .retain(|s| s.from_uuid != uuid && s.to_uuid != uuid);
}

fn synapses_from(working: &CreatureExport, uuid: &str) -> Vec<SynapseExport> {
    working
        .synapses
        .iter()
        .filter(|s| s.from_uuid == uuid)
        .cloned()
        .collect()
}

fn synapses_to(working: &CreatureExport, uuid: &str) -> Vec<SynapseExport> {
    working
        .synapses
        .iter()
        .filter(|s| s.to_uuid == uuid)
        .cloned()
        .collect()
}

fn neuron_by_uuid<'a>(working: &'a CreatureExport, uuid: &str) -> Option<&'a NeuronExport> {
    working.neurons.iter().find(|n| n.uuid == uuid)
}

fn require_ordinary(syn: &SynapseExport) -> Result<(), Refusal> {
    match &syn.synapse_type {
        Some(role) => Err(Refusal::TypedSynapse {
            from: syn.from_uuid.clone(),
            to: syn.to_uuid.clone(),
            role: role.clone(),
        }),
        None => Ok(()),
    }
}

fn reject_aggregate(neuron: &NeuronExport) -> Result<(), Refusal> {
    if squash_of(neuron)?.is_aggregate() {
        Err(Refusal::AggregateTarget {
            uuid: neuron.uuid.clone(),
            squash: squash_name(neuron),
        })
    } else {
        Ok(())
    }
}

fn squash_of(neuron: &NeuronExport) -> Result<SquashType, Refusal> {
    let name = neuron.squash.as_deref().unwrap_or("IDENTITY");
    parse_squash_name(name).map_err(|_| Refusal::UnknownSquash {
        uuid: neuron.uuid.clone(),
        squash: name.to_string(),
    })
}

fn squash_name(neuron: &NeuronExport) -> String {
    neuron.squash.clone().unwrap_or_else(|| "IDENTITY".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::creature::validate_source_creature;
    use crate::fixtures::{creature, neuron, synapse, typed_synapse};
    use neat_core::{compile_creature, creature_to_json};

    fn removal(uuid: &str, strategy: RemovalStrategy) -> OckhamRemoval {
        OckhamRemoval {
            neuron_uuid: uuid.into(),
            strategy,
        }
    }

    /// `input-0 → h_a →(3) output`, `input-0 → h_b →(1) output`. Removing
    /// `h_a` folds `mean·3` into the output bias and leaves `h_b` alone.
    fn two_hidden() -> CreatureExport {
        creature(
            1,
            1,
            vec![
                neuron("hidden", "h_a", 0.0, Some("IDENTITY")),
                neuron("hidden", "h_b", 0.0, Some("IDENTITY")),
                neuron("output", "output-0", 0.25, Some("IDENTITY")),
            ],
            vec![
                synapse("input-0", "h_a", 1.0),
                synapse("input-0", "h_b", 1.0),
                synapse("h_a", "output-0", 3.0),
                synapse("h_b", "output-0", 1.0),
            ],
        )
    }

    /// `input-0 → h_up → h_leaf →(2) output` plus an untouched `h_keep`.
    /// Removing `h_leaf` leaves `h_up` with nothing downstream, so the cascade
    /// takes it too.
    fn chain_plus_keep() -> CreatureExport {
        creature(
            1,
            1,
            vec![
                neuron("hidden", "h_up", 0.1, Some("IDENTITY")),
                neuron("hidden", "h_leaf", 0.0, Some("IDENTITY")),
                neuron("hidden", "h_keep", 0.0, Some("IDENTITY")),
                neuron("output", "output-0", 0.0, Some("IDENTITY")),
            ],
            vec![
                synapse("input-0", "h_up", 1.0),
                synapse("h_up", "h_leaf", 1.0),
                synapse("h_leaf", "output-0", 2.0),
                synapse("input-0", "h_keep", 1.0),
                synapse("h_keep", "output-0", 1.0),
            ],
        )
    }

    fn applied(r: &OckhamRemoval, target: &CreatureExport) -> CreatureExport {
        match apply(r, target).unwrap() {
            Application::Applied { creature, .. } => *creature,
            Application::AlreadyPresent => panic!("expected the removal to apply"),
        }
    }

    #[test]
    fn target_collapse_preserves_parallel_cross_products_and_both_biases() {
        let parent = creature(
            2,
            2,
            vec![
                neuron("hidden", "relay", 0.5, Some("IDENTITY")),
                neuron("output", "output-0", 0.25, Some("IDENTITY")),
                neuron("output", "output-1", -1.0, Some("IDENTITY")),
            ],
            vec![
                synapse("input-0", "relay", 2.0),
                synapse("input-1", "relay", -3.0),
                synapse("input-0", "output-0", 5.0),
                synapse("relay", "output-0", 4.0),
                synapse("relay", "output-1", -2.0),
            ],
        );
        let original = parent.clone();
        let result = applied(
            &removal("relay", RemovalStrategy::IdentityCollapse),
            &parent,
        );
        assert_eq!(parent, original);
        assert!(result.neurons.iter().all(|n| n.uuid != "relay"));
        // 0.25 + 0.5*4, and -1 + 0.5*(-2).
        assert_eq!(
            result.neurons.iter().map(|n| n.bias).collect::<Vec<_>>(),
            vec![2.25, -2.0]
        );
        for (from, to, expected) in [
            ("input-0", "output-0", 13.0),
            ("input-1", "output-0", -12.0),
            ("input-0", "output-1", -4.0),
            ("input-1", "output-1", 6.0),
        ] {
            // Existing 5 + 2*4, then the other three incoming*outgoing products.
            assert_eq!(
                result
                    .synapses
                    .iter()
                    .find(|s| s.from_uuid == from && s.to_uuid == to)
                    .unwrap()
                    .weight,
                expected
            );
        }
        assert_eq!(result.synapses.len(), 2 * 2);
    }

    #[test]
    fn mean_characterisation_preserves_sequential_rounding_and_metadata() {
        let mut parent = two_hidden();
        parent.neurons.last_mut().unwrap().bias = 9007199254740992.0;
        let edge = parent
            .synapses
            .iter_mut()
            .find(|s| s.from_uuid == "h_a" && s.to_uuid == "output-0")
            .unwrap();
        edge.weight = 1.0;
        let mut last = edge.clone();
        last.weight = -9007199254740992.0;
        parent.synapses.push(last);
        parent.memetic =
            Some(serde_json::from_value(serde_json::json!({"biases":{},"weights":{}})).unwrap());
        let saved = parent.clone();
        let out = applied(
            &removal("h_a", RemovalStrategy::MeanAblation { mean: 1.0 }),
            &parent,
        );
        assert_eq!(
            out.neurons
                .iter()
                .find(|n| n.uuid == "output-0")
                .unwrap()
                .bias
                .to_bits(),
            0.0f64.to_bits()
        );
        assert_eq!(parent, saved);
        assert!(out.memetic.is_none());
        assert_eq!(out.semantic_version, saved.semantic_version);
        assert_eq!(out.forward_only, saved.forward_only);
    }

    #[test]
    fn mean_ablation_reproduces_the_expected_transformation() {
        let parent = two_hidden();
        let out = applied(
            &removal("h_a", RemovalStrategy::MeanAblation { mean: 0.5 }),
            &parent,
        );
        validate_source_creature(&out).unwrap();
        assert!(!out.neurons.iter().any(|n| n.uuid == "h_a"));
        let output = out.neurons.iter().find(|n| n.uuid == "output-0").unwrap();
        // 0.25 + 0.5 * 3.0
        assert!((output.bias - 1.75).abs() < 1e-12, "{}", output.bias);
        assert!(out.neurons.iter().any(|n| n.uuid == "h_b"));
    }

    #[test]
    fn the_cascade_takes_structure_the_removal_left_dead() {
        let out = applied(
            &removal("h_leaf", RemovalStrategy::MeanAblation { mean: 0.25 }),
            &chain_plus_keep(),
        );
        validate_source_creature(&out).unwrap();
        assert!(!out.neurons.iter().any(|n| n.uuid == "h_leaf"));
        assert!(
            !out.neurons.iter().any(|n| n.uuid == "h_up"),
            "`h_up` now feeds nothing and must be cleaned up"
        );
        assert!(out.neurons.iter().any(|n| n.uuid == "h_keep"));
    }

    #[test]
    fn a_compatible_evolved_descendant_can_receive_the_removal() {
        // The fleet added `h_new` while Ockham was working. The prune still
        // replays, and the unrelated addition survives.
        let mut descendant = two_hidden();
        descendant
            .neurons
            .insert(2, neuron("hidden", "h_new", 0.0, Some("IDENTITY")));
        descendant.synapses.push(synapse("input-0", "h_new", 0.75));
        descendant.synapses.push(synapse("h_new", "output-0", 1.0));
        sort_synapses_canonically(&mut descendant);
        validate_source_creature(&descendant).unwrap();

        let out = applied(
            &removal("h_a", RemovalStrategy::MeanAblation { mean: 0.5 }),
            &descendant,
        );
        validate_source_creature(&out).unwrap();
        assert!(!out.neurons.iter().any(|n| n.uuid == "h_a"));
        assert!(out.neurons.iter().any(|n| n.uuid == "h_new"));
    }

    #[test]
    fn an_already_removed_uuid_is_idempotently_skipped() {
        let out = applied(
            &removal("h_a", RemovalStrategy::MeanAblation { mean: 0.5 }),
            &two_hidden(),
        );
        assert_eq!(
            apply(
                &removal("h_a", RemovalStrategy::MeanAblation { mean: 0.5 }),
                &out
            )
            .unwrap(),
            Application::AlreadyPresent
        );
        // And on a champion that never had it at all.
        assert_eq!(
            apply(
                &removal("never-existed", RemovalStrategy::IdentityCollapse),
                &two_hidden()
            )
            .unwrap(),
            Application::AlreadyPresent
        );
    }

    #[test]
    fn identity_collapse_bypasses_exactly() {
        // input →(a=2) h_mid(bias 0.5) →(b=3) output(bias 0.25)
        let parent = creature(
            1,
            1,
            vec![
                neuron("hidden", "h_mid", 0.5, Some("IDENTITY")),
                neuron("hidden", "h_keep", 0.0, Some("IDENTITY")),
                neuron("output", "output-0", 0.25, Some("IDENTITY")),
            ],
            vec![
                synapse("input-0", "h_mid", 2.0),
                synapse("input-0", "h_keep", 1.0),
                synapse("h_mid", "output-0", 3.0),
                synapse("h_keep", "output-0", 1.0),
            ],
        );
        let out = applied(
            &removal("h_mid", RemovalStrategy::IdentityCollapse),
            &parent,
        );
        validate_source_creature(&out).unwrap();
        let output = out.neurons.iter().find(|n| n.uuid == "output-0").unwrap();
        assert!((output.bias - (0.25 + 0.5 * 3.0)).abs() < 1e-12);
        let bypass = out
            .synapses
            .iter()
            .find(|s| s.from_uuid == "input-0" && s.to_uuid == "output-0")
            .expect("x -> z bypass");
        assert!((bypass.weight - 6.0).abs() < 1e-12, "{bypass:?}");
    }

    #[test]
    fn a_recorded_identity_collapse_is_never_silently_downgraded() {
        // The champion's `h_a` is TANH, not IDENTITY: the recorded exact
        // collapse cannot be reproduced, so it fails closed rather than
        // substituting the approximate ablation.
        let mut parent = two_hidden();
        parent.neurons[0].squash = Some("TANH".into());
        let err = apply(&removal("h_a", RemovalStrategy::IdentityCollapse), &parent).unwrap_err();
        assert!(err.to_string().contains("not IDENTITY"), "{err}");
    }

    #[test]
    fn a_structural_conflict_fails_closed_with_a_reason() {
        // A typed synapse incident to the neuron: the `IF` role arithmetic is
        // not a plain sum, so neither strategy can fold it.
        let parent = creature(
            1,
            1,
            vec![
                neuron("constant", "one", 1.0, None),
                neuron("hidden", "h_cond", 0.0, Some("IDENTITY")),
                neuron("hidden", "h_if", 0.0, Some("IF")),
                neuron("output", "output-0", 0.0, Some("IDENTITY")),
            ],
            vec![
                synapse("input-0", "h_cond", 1.0),
                typed_synapse("h_cond", "h_if", 1.0, "condition"),
                typed_synapse("one", "h_if", 1.0, "positive"),
                typed_synapse("one", "h_if", -1.0, "negative"),
                synapse("h_if", "output-0", 1.0),
            ],
        );
        validate_source_creature(&parent).unwrap();
        let err = apply(
            &removal("h_cond", RemovalStrategy::MeanAblation { mean: 0.5 }),
            &parent,
        )
        .unwrap_err();
        assert!(err.to_string().contains("typed synapse"), "{err}");
    }

    #[test]
    fn a_non_hidden_target_and_a_non_finite_mean_fail_closed() {
        let parent = two_hidden();
        let err = apply(
            &removal("output-0", RemovalStrategy::MeanAblation { mean: 0.5 }),
            &parent,
        )
        .unwrap_err();
        assert!(err.to_string().contains("not hidden"), "{err}");

        let err = apply(
            &removal(
                "h_a",
                RemovalStrategy::MeanAblation {
                    mean: f64::INFINITY,
                },
            ),
            &parent,
        )
        .unwrap_err();
        assert!(err.to_string().contains("not finite"), "{err}");
    }

    #[test]
    fn an_aggregate_downstream_neighbour_fails_closed() {
        let parent = creature(
            1,
            1,
            vec![
                neuron("constant", "one", 1.0, None),
                neuron("hidden", "h_a", 0.0, Some("IDENTITY")),
                neuron("output", "output-0", 0.0, Some("MINIMUM")),
            ],
            vec![
                synapse("input-0", "h_a", 1.0),
                synapse("h_a", "output-0", 1.0),
                synapse("one", "output-0", 1.0),
            ],
        );
        let err = apply(
            &removal("h_a", RemovalStrategy::MeanAblation { mean: 0.5 }),
            &parent,
        )
        .unwrap_err();
        assert!(err.to_string().contains("aggregate"), "{err}");
    }

    #[test]
    fn the_source_champion_is_never_modified() {
        let parent = two_hidden();
        let before = creature_to_json(&parent).unwrap();
        let _ = applied(
            &removal("h_a", RemovalStrategy::MeanAblation { mean: 0.5 }),
            &parent,
        );
        assert_eq!(creature_to_json(&parent).unwrap(), before);
    }

    #[test]
    fn removed_uuids_report_the_cascade_too() {
        let out = apply(
            &removal("h_leaf", RemovalStrategy::MeanAblation { mean: 0.25 }),
            &chain_plus_keep(),
        )
        .unwrap();
        match out {
            Application::Applied { removed_uuids, .. } => {
                assert!(removed_uuids.contains(&"h_leaf".to_string()));
                assert!(removed_uuids.contains(&"h_up".to_string()));
            }
            Application::AlreadyPresent => panic!("expected the removal to apply"),
        }
    }

    #[test]
    fn an_orphaned_hidden_left_by_the_removal_is_folded_by_core_cleanup() {
        // input-0 -> h_a -> h_down(tanh, bias 0.3) -> output, plus input-0 -> output.
        // Expected: the replay behaves as the parent with `h_a` replaced by its
        // recorded mean, i.e. `x + 2·tanh(0.3 + 0.5) + 0.1`.
        let parent = creature(
            1,
            1,
            vec![
                neuron("hidden", "h_a", 0.0, Some("IDENTITY")),
                neuron("hidden", "h_down", 0.3, Some("TANH")),
                neuron("output", "output-0", 0.1, Some("IDENTITY")),
            ],
            vec![
                synapse("input-0", "h_a", 1.0),
                synapse("h_a", "h_down", 1.0),
                synapse("h_down", "output-0", 2.0),
                synapse("input-0", "output-0", 1.0),
            ],
        );
        validate_source_creature(&parent).unwrap();
        let r = removal("h_a", RemovalStrategy::MeanAblation { mean: 0.5 });
        let (out, removed_uuids) = match apply(&r, &parent).unwrap() {
            Application::Applied {
                creature,
                removed_uuids,
                ..
            } => (*creature, removed_uuids),
            Application::AlreadyPresent => panic!("expected the removal to apply"),
        };
        validate_source_creature(&out).unwrap();
        assert!(!out.neurons.iter().any(|n| n.uuid == "h_a"));
        assert!(
            !out.neurons
                .iter()
                .any(|n| n.uuid == "h_down" && n.neuron_type == "hidden"),
            "core folds the orphaned `h_down` into constant support"
        );
        // Whatever core reports as removed, `h_a` comes first and is not repeated.
        assert_eq!(removed_uuids.first().map(String::as_str), Some("h_a"));
        assert_eq!(removed_uuids.iter().filter(|u| *u == "h_a").count(), 1);
        assert_eq!(
            removed_uuids.iter().any(|u| u == "h_down"),
            !out.neurons.iter().any(|n| n.uuid == "h_down"),
            "removed_uuids must agree with the neurons core actually dropped: {removed_uuids:?}"
        );

        let mut after = compile_creature(&out).unwrap();
        for x in [-1.0_f32, 0.0, 0.7] {
            let expected = x + 2.0 * (0.3_f32 + 0.5).tanh() + 0.1;
            let got = after.activate(&[x], 1)[0];
            assert!((got - expected).abs() < 1e-5, "x={x}: {got} vs {expected}");
        }
    }

    fn applied_with_removed(
        r: &OckhamRemoval,
        parent: &CreatureExport,
    ) -> (CreatureExport, Vec<String>) {
        match apply(r, parent).unwrap() {
            Application::Applied {
                creature,
                removed_uuids,
                ..
            } => (*creature, removed_uuids),
            Application::AlreadyPresent => panic!("expected the removal to apply"),
        }
    }

    fn refusal(r: &OckhamRemoval, parent: &CreatureExport) -> String {
        match apply(r, parent) {
            Err(Incompatibility::Precondition(m)) => m,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    fn bias_of(c: &CreatureExport, uuid: &str) -> f64 {
        neuron_by_uuid(c, uuid).unwrap().bias
    }

    fn weight_of(c: &CreatureExport, from: &str, to: &str) -> f64 {
        c.synapses
            .iter()
            .find(|s| s.from_uuid == from && s.to_uuid == to)
            .unwrap_or_else(|| panic!("no synapse {from}->{to}"))
            .weight
    }

    /// `parent` with `h_a` replaced by its recorded mean, evaluated at `x`.
    fn assert_matches_at(out: &CreatureExport, expected: impl Fn(f32) -> f32) {
        validate_source_creature(out).unwrap();
        let mut net = compile_creature(out).unwrap();
        for x in [-1.0_f32, 0.0, 0.7] {
            let got = net.activate(&[x], 1)[0];
            let want = expected(x);
            assert!((got - want).abs() < 1e-5, "x={x}: {got} vs {want}");
        }
    }

    /// `input-0 -> h_a -> h_o(TANH, bias 0.2)`: ablating `h_a` (mean 0.5)
    /// orphans `h_o`, which becomes the constant `tanh(0.7)`.
    fn orphaning_parent(
        extra_neurons: Vec<NeuronExport>,
        extra: Vec<SynapseExport>,
    ) -> CreatureExport {
        let mut neurons = extra_neurons;
        let first_non_constant = neurons
            .iter()
            .position(|n| n.neuron_type != "constant")
            .unwrap_or(neurons.len());
        neurons.splice(
            first_non_constant..first_non_constant,
            [
                neuron("hidden", "h_a", 0.0, Some("IDENTITY")),
                neuron("hidden", "h_o", 0.2, Some("TANH")),
            ],
        );
        let mut synapses = vec![synapse("input-0", "h_a", 1.0), synapse("h_a", "h_o", 1.0)];
        synapses.extend(extra);
        let parent = creature(1, 1, neurons, synapses);
        validate_source_creature(&parent).unwrap();
        parent
    }

    #[test]
    fn an_orphan_beside_an_existing_constant_folds_into_its_weight_not_a_bias() {
        // The old Rebase cascade wrote `bias(h_z) += tanh(0.7)`; core's cleanup
        // adds `tanh(0.7)` to the existing `one -> h_z` weight instead.
        let parent = orphaning_parent(
            vec![
                neuron("constant", "one", 1.0, None),
                neuron("hidden", "h_z", 0.1, Some("TANH")),
                neuron("output", "output-0", 0.0, Some("IDENTITY")),
            ],
            vec![
                synapse("one", "h_z", 0.5),
                synapse("h_o", "h_z", 1.0),
                synapse("input-0", "h_z", 1.0),
                synapse("h_z", "output-0", 1.0),
            ],
        );
        let r = removal("h_a", RemovalStrategy::MeanAblation { mean: 0.5 });
        let (out, removed_uuids) = applied_with_removed(&r, &parent);
        assert_eq!(removed_uuids, ["h_a", "h_o"]);
        let folded = 0.5 + 0.7_f64.tanh();
        assert!((weight_of(&out, "one", "h_z") - folded).abs() < 1e-6);
        assert_eq!(
            bias_of(&out, "h_z"),
            0.1,
            "the orphan is not folded into a bias"
        );
        assert_matches_at(&out, |x| (x + 0.1 + 0.5 + 0.7_f32.tanh()).tanh());
    }

    #[test]
    fn core_cleanup_rescales_a_non_unit_constant_it_did_not_need_to_touch() {
        // `c_k` (bias 0.4) is unrelated to the removal. When core cleanup runs,
        // it canonicalises constant support over the whole champion: `c_k`
        // becomes bias 1 and `c_k -> h_b` absorbs the old bias (0.3 · 0.4).
        let parent = orphaning_parent(
            vec![
                neuron("constant", "c_k", 0.4, None),
                neuron("hidden", "h_b", 0.0, Some("TANH")),
                neuron("output", "output-0", 0.0, Some("IDENTITY")),
            ],
            vec![
                synapse("c_k", "h_b", 0.3),
                synapse("h_o", "output-0", 1.0),
                synapse("input-0", "h_b", 1.0),
                synapse("h_b", "output-0", 1.0),
            ],
        );
        let r = removal("h_a", RemovalStrategy::MeanAblation { mean: 0.5 });
        let (out, removed_uuids) = applied_with_removed(&r, &parent);
        assert_eq!(removed_uuids, ["h_a", "h_o"]);
        assert_eq!(bias_of(&out, "c_k"), 1.0);
        assert!((weight_of(&out, "c_k", "h_b") - 0.12).abs() < 1e-12);
        assert!((weight_of(&out, "c_k", "output-0") - 0.7_f64.tanh()).abs() < 1e-6);
        assert_matches_at(&out, |x| (x + 0.12).tanh() + 0.7_f32.tanh());
    }

    #[test]
    fn core_cleanup_merges_constants_beyond_its_cap_and_reports_them() {
        // Four bias-1 constants: core keeps three, merges `c4` into `c1`, and
        // the merged constant is reported in `removed_uuids`.
        let parent = orphaning_parent(
            vec![
                neuron("constant", "c1", 1.0, None),
                neuron("constant", "c2", 1.0, None),
                neuron("constant", "c3", 1.0, None),
                neuron("constant", "c4", 1.0, None),
                neuron("hidden", "h_b", 0.0, Some("TANH")),
                neuron("output", "output-0", 0.0, Some("IDENTITY")),
            ],
            vec![
                synapse("c1", "h_b", 0.1),
                synapse("c2", "h_b", 0.2),
                synapse("c3", "output-0", 0.3),
                synapse("c4", "output-0", 0.4),
                synapse("h_o", "output-0", 1.0),
                synapse("input-0", "h_b", 1.0),
                synapse("h_b", "output-0", 1.0),
            ],
        );
        let r = removal("h_a", RemovalStrategy::MeanAblation { mean: 0.5 });
        let (out, removed_uuids) = applied_with_removed(&r, &parent);
        assert_eq!(removed_uuids, ["h_a", "c4", "h_o"]);
        let constants: Vec<&str> = out
            .neurons
            .iter()
            .filter(|n| n.neuron_type == "constant")
            .map(|n| n.uuid.as_str())
            .collect();
        assert_eq!(constants, ["c1", "c2", "c3"]);
        assert!((weight_of(&out, "c1", "output-0") - (0.4 + 0.7_f64.tanh())).abs() < 1e-6);
        assert_matches_at(&out, |x| (x + 0.3).tanh() + 0.3 + 0.4 + 0.7_f32.tanh());
    }

    #[test]
    fn a_removal_that_leaves_nothing_to_clean_keeps_every_constant_untouched() {
        // Core is not called when nothing is dead or orphaned, so an unrelated
        // non-unit constant keeps its bias and weight under both strategies.
        let parent = creature(
            1,
            1,
            vec![
                neuron("constant", "c_k", 0.4, None),
                neuron("hidden", "h_a", 0.0, Some("IDENTITY")),
                neuron("hidden", "h_b", 0.0, Some("TANH")),
                neuron("output", "output-0", 0.0, Some("IDENTITY")),
            ],
            vec![
                synapse("c_k", "h_b", 0.3),
                synapse("input-0", "h_a", 1.0),
                synapse("h_a", "output-0", 2.0),
                synapse("input-0", "h_b", 1.0),
                synapse("h_b", "output-0", 1.0),
            ],
        );
        validate_source_creature(&parent).unwrap();
        for strategy in [
            RemovalStrategy::MeanAblation { mean: 0.5 },
            RemovalStrategy::IdentityCollapse,
        ] {
            let (out, removed_uuids) = applied_with_removed(&removal("h_a", strategy), &parent);
            assert_eq!(removed_uuids, ["h_a"]);
            assert_eq!(bias_of(&out, "c_k"), 0.4);
            assert_eq!(weight_of(&out, "c_k", "h_b"), 0.3);
        }
        let (out, _) =
            applied_with_removed(&removal("h_a", RemovalStrategy::IdentityCollapse), &parent);
        assert_matches_at(&out, |x| 2.0 * x + (x + 0.12).tanh());
    }

    #[test]
    fn an_orphan_with_a_typed_outward_synapse_fails_closed() {
        let parent = orphaning_parent(
            vec![
                neuron("constant", "one", 1.0, None),
                neuron("hidden", "h_if", 0.0, Some("IF")),
                neuron("output", "output-0", 0.0, Some("IDENTITY")),
            ],
            vec![
                typed_synapse("h_o", "h_if", 1.0, "condition"),
                typed_synapse("one", "h_if", 1.0, "positive"),
                typed_synapse("one", "h_if", -1.0, "negative"),
                synapse("h_if", "output-0", 1.0),
                synapse("input-0", "output-0", 1.0),
            ],
        );
        let m = refusal(
            &removal("h_a", RemovalStrategy::MeanAblation { mean: 0.5 }),
            &parent,
        );
        assert!(m.contains("typed synapse") && m.contains("h_o"), "{m}");
    }

    #[test]
    fn an_orphan_feeding_an_aggregate_neuron_fails_closed() {
        let parent = orphaning_parent(
            vec![neuron("output", "output-0", 0.0, Some("MINIMUM"))],
            vec![
                synapse("h_o", "output-0", 1.0),
                synapse("input-0", "output-0", 1.0),
            ],
        );
        let m = refusal(
            &removal("h_a", RemovalStrategy::MeanAblation { mean: 0.5 }),
            &parent,
        );
        assert!(m.contains("aggregate") && m.contains("output-0"), "{m}");
    }

    // ---- Issue #150: no exact zero-weight synapses from structural edits ----

    fn collapse_y() -> OckhamRemoval {
        removal("y", RemovalStrategy::IdentityCollapse)
    }

    /// `input-0 -> h_keep -> output-0` (weight 1) keeps the output fed whatever
    /// happens to the edges under test.
    fn with_keep(mut neurons: Vec<NeuronExport>, mut edges: Vec<SynapseExport>) -> CreatureExport {
        neurons.push(neuron("hidden", "h_keep", 0.0, Some("IDENTITY")));
        neurons.push(neuron("output", "output-0", 0.0, Some("IDENTITY")));
        edges.push(synapse("input-0", "h_keep", 1.0));
        edges.push(synapse("h_keep", "output-0", 1.0));
        creature(1, 1, neurons, edges)
    }

    fn no_zero_edges(c: &CreatureExport) {
        for s in &c.synapses {
            assert!(
                s.weight != 0.0,
                "zero weight {} -> {}",
                s.from_uuid,
                s.to_uuid
            );
        }
    }

    /// `x -> y -> z` with a direct `x -> z` of weight `direct`. The bypass
    /// `0.5 * 2.0 = 1.0` merges into the direct edge, so `direct = -1.0`
    /// cancels it to exactly zero and `direct = -0.5` leaves `0.5`.
    fn bypass_parent(direct: f64) -> CreatureExport {
        with_keep(
            vec![neuron("hidden", "y", 0.0, Some("IDENTITY"))],
            vec![
                synapse("input-0", "y", 0.5),
                synapse("y", "output-0", 2.0),
                synapse("input-0", "output-0", direct),
            ],
        )
    }

    fn cancelling_parent() -> CreatureExport {
        bypass_parent(-1.0)
    }

    /// Core (neat-core #909) refuses a collapse that would leave an exact-zero
    /// edge; Rebase fails closed with that message and leaves the parent as it was.
    fn assert_refused_unchanged(parent: &CreatureExport, expected: &str) {
        let saved = parent.clone();
        assert_eq!(refusal(&collapse_y(), parent), expected);
        assert_eq!(*parent, saved);
    }

    #[test]
    fn exact_cancellation_is_refused() {
        assert_refused_unchanged(
            &cancelling_parent(),
            "candidate failed validation: bypass would cancel input-0 -> output-0 to an exact-zero weight",
        );
    }

    #[test]
    fn a_non_cancelling_bypass_applies_and_leaves_no_zero_edge() {
        // The control for the refusal above: only the probed weight differs.
        let parent = bypass_parent(-0.5);
        let out = applied(&collapse_y(), &parent);
        no_zero_edges(&out);
        assert_eq!(weight_of(&out, "input-0", "output-0"), 0.5);
        assert_eq!(out.synapses.len(), 3);
        // x * 0.5 (merged edge) + x * 1.0 (h_keep).
        assert_matches_at(&out, |x| 1.5 * x);
    }

    #[test]
    fn negative_zero_incoming_edge_is_refused() {
        let parent = with_keep(
            vec![neuron("hidden", "y", 0.0, Some("IDENTITY"))],
            vec![synapse("input-0", "y", -0.0), synapse("y", "output-0", 2.0)],
        );
        assert_refused_unchanged(
            &parent,
            "candidate failed validation: bypass would create an exact-zero edge input-0 -> output-0",
        );
    }

    #[test]
    fn underflowing_product_is_refused() {
        let parent = with_keep(
            vec![neuron("hidden", "y", 0.0, Some("IDENTITY"))],
            vec![
                synapse("input-0", "y", 1e-200),
                synapse("y", "output-0", 1e-200),
            ],
        );
        assert_refused_unchanged(
            &parent,
            "candidate failed validation: bypass would create an exact-zero edge input-0 -> output-0",
        );
    }

    #[test]
    fn small_non_zero_residue_is_kept() {
        let parent = with_keep(
            vec![neuron("hidden", "y", 0.0, Some("IDENTITY"))],
            vec![
                synapse("input-0", "y", 1e-30),
                synapse("y", "output-0", 1e-10),
            ],
        );
        let out = applied(&collapse_y(), &parent);
        let w = weight_of(&out, "input-0", "output-0");
        assert!(w != 0.0 && (w - 1e-40).abs() < 1e-52, "{w:e}");
    }

    #[test]
    fn a_cancelled_feeder_bypass_is_refused() {
        let parent = with_keep(
            vec![
                neuron("hidden", "y", 0.0, Some("IDENTITY")),
                neuron("hidden", "f", 0.0, Some("IDENTITY")),
            ],
            vec![
                synapse("input-0", "f", 1.0),
                synapse("f", "y", 0.5),
                synapse("y", "output-0", 2.0),
                synapse("f", "output-0", -1.0),
            ],
        );
        assert_refused_unchanged(
            &parent,
            "candidate failed validation: bypass would cancel f -> output-0 to an exact-zero weight",
        );
    }

    #[test]
    fn a_cancelling_bypass_into_a_required_zero_is_refused() {
        // The output's only inbound edge would cancel; core refuses the
        // collapse rather than keeping a zero inbound edge.
        let parent = creature(
            1,
            1,
            vec![
                neuron("hidden", "y", 0.0, Some("IDENTITY")),
                neuron("output", "output-0", 0.0, Some("IDENTITY")),
            ],
            vec![
                synapse("input-0", "y", 0.5),
                synapse("y", "output-0", 2.0),
                synapse("input-0", "output-0", -1.0),
            ],
        );
        assert_refused_unchanged(
            &parent,
            "candidate failed validation: bypass would cancel input-0 -> output-0 to an exact-zero weight",
        );
    }

    #[test]
    fn overflowing_product_fails_closed() {
        let parent = with_keep(
            vec![neuron("hidden", "y", 0.0, Some("IDENTITY"))],
            vec![
                synapse("input-0", "y", 1e200),
                synapse("y", "output-0", 1e200),
            ],
        );
        let saved = parent.clone();
        assert!(apply(&collapse_y(), &parent).is_err());
        assert_eq!(parent, saved);
    }

    #[test]
    fn repeated_application_is_byte_identical_and_already_pruned() {
        // `input-1 -> h_keep` is an exact zero the champion already carries,
        // beside the live `input-0 -> h_keep`, so core's prune treats it as
        // redundant.
        let base = bypass_parent(-0.5);
        let mut synapses = base.synapses.clone();
        synapses.push(synapse("input-1", "h_keep", 0.0));
        let parent = creature(2, 1, base.neurons.clone(), synapses);
        let first = applied(&collapse_y(), &parent);
        let second = applied(&collapse_y(), &parent);
        assert_eq!(
            creature_to_json(&first).unwrap(),
            creature_to_json(&second).unwrap()
        );
        no_zero_edges(&first);
        assert!(
            !first
                .synapses
                .iter()
                .any(|s| s.from_uuid == "input-1" && s.to_uuid == "h_keep")
        );
        let pruned = neat_core::prune_zero_weight_synapses(&first);
        assert_eq!(pruned.removed_zero_synapses, 0);
    }

    // ---- Issue #150: pruning work is once per completed edit ----

    /// `k` inputs, each feeding `y` (0.5) and the output directly (-0.5), with
    /// `y -> output-0` (2.0). Collapsing `y` merges all `k` bypasses (1.0) into
    /// the direct edges at once, leaving 0.5 on each.
    fn wide_merging_parent(k: usize) -> CreatureExport {
        let mut edges = vec![synapse("y", "output-0", 2.0)];
        for i in 0..k {
            let input = format!("input-{i}");
            edges.push(synapse(&input, "y", 0.5));
            edges.push(synapse(&input, "output-0", -0.5));
        }
        edges.push(synapse("input-0", "h_keep", 1.0));
        edges.push(synapse("h_keep", "output-0", 1.0));
        creature(
            k,
            1,
            vec![
                neuron("hidden", "y", 0.0, Some("IDENTITY")),
                neuron("hidden", "h_keep", 0.0, Some("IDENTITY")),
                neuron("output", "output-0", 0.0, Some("IDENTITY")),
            ],
            edges,
        )
    }

    #[test]
    fn zero_pruning_runs_once_per_edit_whatever_the_edge_count() {
        for k in [1_usize, 16, 256] {
            let parent = wide_merging_parent(k);
            assert_eq!(parent.synapses.len(), 2 * k + 3);
            let before = zero_prune_runs();
            let out = applied(&collapse_y(), &parent);
            assert_eq!(
                zero_prune_runs() - before,
                1,
                "k={k}: one completed edit must run the zero prune exactly once"
            );
            no_zero_edges(&out);
            // k merged input -> output edges plus the two h_keep edges.
            assert_eq!(out.synapses.len(), k + 2, "k={k}: every bypass merged");
        }
    }

    #[test]
    fn a_refused_or_already_present_removal_does_no_pruning_work() {
        let before = zero_prune_runs();
        // Refused before any edit: `h_up` is not IDENTITY-collapsible here.
        let mut parent = chain_plus_keep();
        parent.neurons[0].squash = Some("TANH".into());
        let _ = refusal(&removal("h_up", RemovalStrategy::IdentityCollapse), &parent);
        // Already present: the neuron is absent.
        let absent = removal("no-such-neuron", RemovalStrategy::IdentityCollapse);
        assert!(matches!(
            apply(&absent, &parent).unwrap(),
            Application::AlreadyPresent
        ));
        assert_eq!(zero_prune_runs(), before);
    }
}
