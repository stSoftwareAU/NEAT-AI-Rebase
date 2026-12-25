//! The NEAT-AI-Forests graft adapter (Issue #2).
//!
//! A Forest patch is a small tree of residual corrections for one output. This
//! module replays it onto **whatever champion the fleet has reached**, using
//! the same layout Forests itself emits, so a patch accepted on ancestor `A`
//! lands on descendant `B` as the same structure it would have landed on `A`.
//!
//! ## Layout
//!
//! Every neuron the graft appends is named `forest-<patch id>-…`:
//!
//! ```text
//! shared:     three bias-1 constants, one per synapse role, reused from the
//!             creature's own bias-1 constants where it has them, else created
//!             once as `forest-one-a/b/c` (GraftConstants::Shared, the default)
//! per split:  ifN     hidden IF, bias 0
//!                 condition:  input-f (weight w_f per term) and the condition
//!                             constant (weight = −threshold)
//!                 positive:   right child ifN (weight 1) | positive constant
//!                             (weight = right leaf)
//!                 negative:   left  child ifN (weight 1) | negative constant
//!                             (weight = left leaf)
//! root ifN ──(weight 1/gain)──▶ anchor
//!
//! exceptions (Issue #150): exact-zero condition edges that core's
//!             `redundant_zero_role_edges` reports as redundant are not emitted,
//!             so a threshold of 0.0 gets no condition-constant edge and a 0.0
//!             term beside another term is dropped; if no split keeps a
//!             condition-constant edge, a new condition constant is not added.
//!             A split that omitted any such edge is named `ifN-z<list>`, which
//!             records the omitted terms and a `-0.0` threshold so harvest
//!             rebuilds the patch under its own id
//! ```
//!
//! The node construction itself is NEAT-AI-core's canonical
//! [`graft_if_nodes`]: Rebase describes the post-order batch and core places,
//! orders and validates it. Nothing here hand-writes synapse roles.
//!
//! ## Idempotence
//!
//! [`crate::patch::Patch::id`] is a digest of the correction itself, and it
//! prefixes every appended neuron. So "is this patch already on the champion?"
//! is a prefix scan — no host exclusion, no bookkeeping, and it works on a
//! champion that reached the population through a path Rebase never saw. A
//! patch already present is a clean no-op ([`Application::AlreadyPresent`]),
//! never an error.
//!
//! ## The anchor walk
//!
//! A point-wise output takes the correction in its pre-squash sum and an `IF`
//! output takes it on both branches — both are the output neuron itself. A
//! `MINIMUM`/`MAXIMUM` clamp is different: its value is one weighted source, so
//! an extra synapse competes with it rather than adding to it. But that shape
//! is *linear in the source it selects*, so the walk steps past the clamp onto
//! the source, multiplying the gain, and the root's outward edge carries
//! `1 / gain` so the patch's leaves stay in the output space its residuals were
//! measured in. The walk descends only where the choice is unambiguous, and
//! fails closed otherwise. Nothing pre-existing is ever rewritten.
//!
//! NEAT-AI-Forests now uses these definitions directly (NEAT-AI-Forests Issue
//! #184) — the patch types in [`crate::patch`] and the graft helpers below
//! ([`free_one_names`], [`allocate_ones`], [`with_constants`],
//! [`resolve_anchor`]) — so a rebased candidate is the same creature Forests
//! would have published, only on a newer parent.

use std::collections::{HashMap, HashSet};

use neat_core::{
    CreatureExport, IfNodeSpec, NeuronExport, RelaySpec, SquashType, SynapseType, ZeroEdgeSource,
    graft_if_nodes, graft_relay_node, parse_squash_name, redundant_zero_role_edges,
};

use crate::adapter::Application;
use crate::compat::Incompatibility;
use crate::creature::{output_uuid, outputs_are_last, validate_creature};
use crate::patch::{MAX_PATCH_DEPTH, Node, Patch};

/// How far past aggregate neurons the anchor walk descends.
///
/// The production chain is two clamps deep; the bound only stops a
/// pathological creature from being walked forever.
const MAX_ANCHOR_DEPTH: usize = 8;

/// Who owns the three bias-1 constants a graft's `IF` nodes read.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Default,
    serde::Serialize,
    serde::Deserialize,
    clap::ValueEnum,
)]
#[serde(rename_all = "kebab-case")]
pub enum GraftConstants {
    /// One set of three shared by every patch on the creature — reused from
    /// the champion's own bias-1 constants where it has them, else created
    /// once as `forest-one-a/b/c`. The default, and what Forests emits.
    #[default]
    Shared,
    /// Three constants per patch, named for it. A patch's `IF` nodes then
    /// depend only on constants that patch introduced.
    PerPatch,
}

/// How a correction reaches both branches of an `IF` anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IfCorrection {
    /// The root feeds both branches directly, as two synapses of different
    /// roles between the same ordered pair. One neuron cheaper; needs
    /// `neat-core` 0.10.6 or newer. The default, and what Forests emits.
    #[default]
    TypedPair,
    /// The root feeds the `positive` branch and an IDENTITY relay carries the
    /// same value into the `negative` one. Kept for creatures that must load
    /// under older runtimes, which silently drop one of a typed pair.
    Relay,
}

/// How a graft is shaped, beyond the patch itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GraftOptions {
    /// Who owns the three bias-1 constants.
    pub constants: GraftConstants,
    /// How a correction reaches both branches of an `IF` anchor.
    pub if_correction: IfCorrection,
}

/// `true` when `target` already carries the structure this patch grafts.
///
/// A prefix scan on `forest-<patch id>-`, which is what the graft names every
/// neuron it appends.
pub fn is_present(patch: &Patch, target: &CreatureExport) -> bool {
    let prefix = format!("{}-", patch.uuid_prefix());
    target.neurons.iter().any(|n| n.uuid.starts_with(&prefix))
}

/// Apply `patch` to a clone of `target` with the default shape.
///
/// # Errors
///
/// [`Incompatibility::Precondition`] when the patch cannot be grafted — a
/// feature or output out of range, a non-finite value, a bare-leaf root, an
/// anchor the walk cannot resolve, or a candidate that fails validation.
pub fn apply(patch: &Patch, target: &CreatureExport) -> Result<Application, Incompatibility> {
    apply_with(patch, target, GraftOptions::default())
}

/// [`apply`], choosing the graft's shape.
///
/// # Errors
///
/// Same conditions as [`apply`].
pub fn apply_with(
    patch: &Patch,
    target: &CreatureExport,
    options: GraftOptions,
) -> Result<Application, Incompatibility> {
    if is_present(patch, target) {
        return Ok(Application::AlreadyPresent);
    }
    let grafted = graft(patch, target, options)?;
    Ok(grafted)
}

fn refuse(message: impl Into<String>) -> Incompatibility {
    Incompatibility::Precondition(message.into())
}

/// Why one of the public graft helpers ([`resolve_anchor`],
/// [`free_one_names`], [`allocate_ones`]) could not do its job.
///
/// [`Display`](std::fmt::Display) gives the text Rebase's own refusals carry,
/// and `From<GraftHelperError> for Incompatibility` wraps that text in
/// [`Incompatibility::Precondition`], so [`apply`] and [`graft_anchor`] refuse
/// with the same messages as before. A caller driving the helpers directly can
/// match on the variant instead of the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraftHelperError {
    /// No neuron a correction can be added to; carries the reason.
    NoAnchor(String),
    /// The output (or a neuron walked to) aggregates with a squash that is
    /// neither additive nor `MINIMUM`/`MAXIMUM`; carries the squash name.
    UnsupportedOutputSquash(String),
    /// A squash name neat-core cannot parse.
    UnknownSquash {
        /// The neuron carrying the squash.
        uuid: String,
        /// The squash name as written.
        name: String,
        /// neat-core's parse error text.
        error: String,
    },
    /// No free constant name; carries the `<prefix>-one-*` pattern.
    NoFreeName(String),
}

impl std::fmt::Display for GraftHelperError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoAnchor(reason) => f.write_str(reason),
            Self::UnsupportedOutputSquash(name) => write!(
                f,
                "output squash `{name}` is neither additive nor linear in any one source"
            ),
            Self::UnknownSquash { uuid, name, error } => {
                write!(f, "squash `{name}` on `{uuid}`: {error}")
            }
            Self::NoFreeName(pattern) => write!(f, "no free constant name for `{pattern}`"),
        }
    }
}

impl std::error::Error for GraftHelperError {}

impl From<GraftHelperError> for Incompatibility {
    fn from(e: GraftHelperError) -> Self {
        refuse(e.to_string())
    }
}

fn graft(
    patch: &Patch,
    target: &CreatureExport,
    options: GraftOptions,
) -> Result<Application, Incompatibility> {
    if patch.version != crate::patch::PATCH_FORMAT_VERSION {
        return Err(refuse(format!(
            "patch format version {} is not supported (this build implements {})",
            patch.version,
            crate::patch::PATCH_FORMAT_VERSION
        )));
    }
    // The `version` field is a label the producer wrote; the shape is what
    // this graft would have to honour. A refinement, a hidden-neuron term or a
    // linear leaf labelled version 1 would otherwise be grafted with its
    // parent, neuron or slopes silently ignored.
    if patch.required_version() > crate::patch::PATCH_FORMAT_VERSION {
        return Err(refuse(format!(
            "patch needs format version {} (a parent, a hidden-neuron term or a linear leaf) but this build grafts version {} only",
            patch.required_version(),
            crate::patch::PATCH_FORMAT_VERSION
        )));
    }
    // Checked before `is_finite` and the emitter, because both recurse once per
    // level of the tree they are handed (Issue #90). A patch that reaches here
    // from anywhere other than a parsed bundle is bounded by this, not by the
    // parse.
    if patch.root.deeper_than(MAX_PATCH_DEPTH) {
        return Err(refuse(format!(
            "patch nests deeper than {MAX_PATCH_DEPTH}; refusing"
        )));
    }
    if !patch.root.is_finite() {
        return Err(refuse(
            "patch carries a non-finite weight, threshold or leaf",
        ));
    }
    if matches!(patch.root, Node::Leaf { .. }) {
        return Err(refuse(
            "patch root is a bare leaf: it would add structure that corrects nothing",
        ));
    }
    if patch.output >= target.output {
        return Err(refuse(format!(
            "patch targets output {} but the champion has {} outputs",
            patch.output, target.output
        )));
    }
    outputs_are_last(target).map_err(|e| refuse(e.to_string()))?;

    let output_neuron = output_uuid(target, patch.output).map_err(|e| refuse(e.to_string()))?;
    let anchor = resolve_anchor(target, &output_neuron).map_err(Incompatibility::from)?;
    // A correction of `c` at the anchor is worth `gain · c` at the output, so
    // the outward edge carries `1 / gain` and the patch's leaves stay in the
    // output space the residuals were measured in.
    let edge = 1.0 / anchor.gain;

    let existing: HashSet<&str> = target.neurons.iter().map(|x| x.uuid.as_str()).collect();
    let prefix = patch.uuid_prefix();
    let (ones, mut new_constants) = allocate_ones(target, &existing, &prefix, options.constants)
        .map_err(Incompatibility::from)?;
    let mut emitter = Emitter {
        prefix,
        ones: RoleOnes {
            condition: ones[0].clone(),
            positive: ones[1].clone(),
            negative: ones[2].clone(),
        },
        specs: Vec::new(),
        counter: 0,
        input: target.input,
        existing: &existing,
        condition_one_used: false,
    };
    let root_uuid = emitter.emit(&patch.root)?;

    let target_is_if = anchor.squash == SquashType::If;
    let relay = if target_is_if && options.if_correction == IfCorrection::Relay {
        Some(emitter.fresh("relay")?)
    } else {
        None
    };
    {
        let root = emitter
            .specs
            .last_mut()
            .expect("a split patch describes at least one node");
        *root = match (target_is_if, relay.is_some()) {
            // Both branches from the one source, no relay in between.
            (true, false) => root
                .clone()
                .with_target_role(anchor.uuid.clone(), edge, SynapseType::Positive)
                .with_target_role(anchor.uuid.clone(), edge, SynapseType::Negative),
            (true, true) => {
                root.clone()
                    .with_target_role(anchor.uuid.clone(), edge, SynapseType::Positive)
            }
            (false, _) => root.clone().with_target(anchor.uuid.clone(), edge),
        };
    }

    // New constants go in front of the first non-constant neuron:
    // `creature_validate` rule 11 rejects a constant that follows a hidden one.
    // Issue #150: when every split's condition constant edge was dropped as a
    // redundant zero, a constant this graft would newly create is dead weight.
    // A champion-owned constant is never in `new_constants`, so is never touched.
    if !emitter.condition_one_used {
        new_constants.retain(|c| c.uuid != emitter.ones.condition);
    }
    let base = with_constants(target, new_constants);
    let mut creature = graft_if_nodes(&base, &emitter.specs)
        .map_err(|e| refuse(format!("NEAT-AI-core refused the graft: {e:?}")))?;
    if let Some(relay) = relay {
        let spec = RelaySpec::new(relay, 0.0)
            .with_source(root_uuid, 1.0)
            .with_target_role(anchor.uuid.clone(), edge, SynapseType::Negative);
        creature = graft_relay_node(&creature, &spec)
            .map_err(|e| refuse(format!("NEAT-AI-core refused the relay: {e:?}")))?;
    }

    let added_uuids: Vec<String> = creature
        .neurons
        .iter()
        .filter(|n| !existing.contains(n.uuid.as_str()))
        .map(|n| n.uuid.clone())
        .collect();

    validate_creature(&creature).map_err(|e| refuse(e.to_string()))?;
    Ok(Application::Applied {
        creature: Box::new(creature),
        added_uuids,
        removed_uuids: Vec::new(),
    })
}

/// The neuron a graft on `output` would attach its correction to, and the gain
/// from there to the output.
///
/// The same walk [`apply`] performs, exposed so a caller can report where its
/// corrections land — on a clamped champion that is a hidden neuron, not the
/// output — and so [`crate::harvest`] can map a grafted root back to the output
/// index it corrects.
///
/// # Errors
///
/// The [`Incompatibility`] the walk fails with; grafting would fail the same way.
pub fn graft_anchor(
    creature: &CreatureExport,
    output: usize,
) -> Result<(String, f64), Incompatibility> {
    if output >= creature.output {
        return Err(refuse(format!(
            "output {output} is beyond the creature's {} outputs",
            creature.output
        )));
    }
    let uuid = output_uuid(creature, output).map_err(|e| refuse(e.to_string()))?;
    let anchor = resolve_anchor(creature, &uuid).map_err(Incompatibility::from)?;
    Ok((anchor.uuid, anchor.gain))
}

/// Where a correction can enter the creature, and what it is worth at the
/// output once it does.
pub struct Anchor {
    /// Neuron the patch root's outward edge attaches to.
    pub uuid: String,
    /// `d(output) / d(anchor activation)` along the branch walked — the
    /// product of the synapse weights passed on the way down.
    pub gain: f64,
    /// The anchor's squash, already parsed.
    pub squash: SquashType,
}

/// Find the neuron a correction for `output_uuid` can be added to, and what a
/// correction there is worth at the output.
///
/// A point-wise or `IF` output is its own anchor. A `MINIMUM`/`MAXIMUM` clamp
/// is walked past onto the one source it selects, multiplying the gain. A
/// `HARD_TANH` behind it clamps its own sum to `[-1, 1]`, so it is an anchor
/// too and keeps its squash. The walk fails closed wherever the choice is
/// ambiguous or not additive.
///
/// # Errors
///
/// - [`GraftHelperError::UnknownSquash`] when a neuron walked to names a squash
///   neat-core cannot parse.
/// - [`GraftHelperError::UnsupportedOutputSquash`] when one aggregates with a
///   squash that is neither additive nor `MINIMUM`/`MAXIMUM`. Core v0.45 has
///   no such aggregate (`MEAN` and `HYPOT` were removed and are now refused as
///   [`GraftHelperError::UnknownSquash`]), so this is a fail-closed guard for
///   any aggregate core adds later.
/// - [`GraftHelperError::NoAnchor`] when the walk finds nowhere a correction can
///   be added (ambiguous or constant-only clamp, zero or non-finite gain, a
///   non-additive squash behind the clamp, or too deep a stack of aggregates).
pub fn resolve_anchor(
    target: &CreatureExport,
    output_uuid: &str,
) -> Result<Anchor, GraftHelperError> {
    let by_uuid: HashMap<&str, &NeuronExport> = target
        .neurons
        .iter()
        .map(|n| (n.uuid.as_str(), n))
        .collect();
    let mut uuid = output_uuid.to_string();
    let mut gain = 1.0f64;
    for depth in 0..=MAX_ANCHOR_DEPTH {
        let neuron = by_uuid
            .get(uuid.as_str())
            .ok_or_else(|| GraftHelperError::NoAnchor(format!("`{uuid}` names no neuron")))?;
        let name = neuron.squash.as_deref().unwrap_or("IDENTITY");
        let squash = parse_squash_name(name).map_err(|e| GraftHelperError::UnknownSquash {
            uuid: uuid.clone(),
            name: name.to_string(),
            error: e.to_string(),
        })?;
        // An `IF` takes the correction on both branches, and an IDENTITY takes
        // it in a sum it does not squash — either is additive wherever it sits.
        if squash == SquashType::If || squash == SquashType::Identity {
            return Ok(Anchor { uuid, gain, squash });
        }
        if squash.is_aggregate() {
            if !matches!(squash, SquashType::Minimum | SquashType::Maximum) {
                // Core v0.45 has no aggregate besides MINIMUM, MAXIMUM and IF
                // (MEAN and HYPOT were removed and now fail to parse above).
                // This guards any aggregate core adds later: one that is not
                // known to be additive or walkable must not be grafted onto.
                return Err(GraftHelperError::UnsupportedOutputSquash(name.to_string()));
            }
            let mut sources = target
                .synapses
                .iter()
                .filter(|s| s.to_uuid == uuid)
                .filter(|s| {
                    by_uuid
                        .get(s.from_uuid.as_str())
                        .is_some_and(|n| n.neuron_type != "constant")
                });
            let Some(step) = sources.next() else {
                return Err(GraftHelperError::NoAnchor(format!(
                    "`{uuid}` (`{name}`) selects between inputs and constants only"
                )));
            };
            if sources.next().is_some() {
                return Err(GraftHelperError::NoAnchor(format!(
                    "`{uuid}` (`{name}`) selects between two or more neurons; no one branch carries the correction"
                )));
            }
            gain *= step.weight;
            if !gain.is_finite() || gain == 0.0 {
                return Err(GraftHelperError::NoAnchor(format!(
                    "the gain through `{uuid}` is {gain}"
                )));
            }
            uuid = step.from_uuid.clone();
            continue;
        }
        // A point-wise squash at the output is the case Forests measures its
        // residuals in, so a correction is additive there. Behind a clamp that
        // space was never measured, so refuse. `HARD_TANH` is the exception: it
        // is `clamp(sum, -1, 1)`, one more clamp on a sum that takes the
        // correction as an IDENTITY's does.
        if depth == 0 || squash == SquashType::HardTanh {
            return Ok(Anchor { uuid, gain, squash });
        }
        return Err(GraftHelperError::NoAnchor(format!(
            "`{uuid}` behind the clamp squashes with `{name}`; a correction added there is not additive at the output"
        )));
    }
    Err(GraftHelperError::NoAnchor(format!(
        "more than {MAX_ANCHOR_DEPTH} aggregates stand between `{output_uuid}` and anything a correction can be added to"
    )))
}

/// The three bias-1 constants a graft's `IF` nodes hang off — one per role.
#[derive(Debug, Clone)]
struct RoleOnes {
    condition: String,
    positive: String,
    negative: String,
}

/// `wanted` UUIDs for bias-1 constants that no neuron in the creature carries.
///
/// Under [`GraftConstants::Shared`] the names are `forest-one-a/b/c`; under
/// [`GraftConstants::PerPatch`] they are `<prefix>-one-c/p/n`. A name already
/// taken is skipped and the next free one used, rather than refusing: refusing
/// would make every later graft on that champion fail too.
///
/// # Errors
///
/// [`GraftHelperError::NoFreeName`] when no free name exists (unreachable for
/// any finite creature).
pub fn free_one_names(
    existing: &HashSet<&str>,
    wanted: usize,
    mode: GraftConstants,
    prefix: &str,
) -> Result<Vec<String>, GraftHelperError> {
    let letters = match mode {
        GraftConstants::Shared => ['a', 'b', 'c'],
        GraftConstants::PerPatch => ['c', 'p', 'n'],
    };
    let mut out: Vec<String> = Vec::with_capacity(wanted);
    for round in 0..=existing.len() + 1 {
        if out.len() == wanted {
            break;
        }
        for letter in letters {
            let base = match mode {
                GraftConstants::Shared => format!("forest-one-{letter}"),
                GraftConstants::PerPatch => format!("{prefix}-one-{letter}"),
            };
            let name = match round {
                0 => base,
                r => format!("{base}{}", r + 1),
            };
            if out.len() < wanted && !existing.contains(name.as_str()) {
                out.push(name);
            }
        }
    }
    if out.len() < wanted {
        // Unreachable for any finite creature; fail closed rather than emit a
        // creature with two neurons under one uuid.
        return Err(GraftHelperError::NoFreeName(format!("{prefix}-one-*")));
    }
    Ok(out)
}

/// Pick the three bias-1 constants a graft's `IF` nodes will read, plus the
/// constant neurons that must be created for them.
///
/// [`GraftConstants::Shared`] reuses up to three of the target's own bias-1
/// constants and creates the remainder; [`GraftConstants::PerPatch`] creates
/// all three, named for the patch (`prefix` is `forest-<patch id>`). A reused
/// constant is never mutated. A **frozen** constant is never reused, because
/// the graft would add a synapse onto it (Forests Issue #176).
///
/// # Errors
///
/// [`GraftHelperError::NoFreeName`] when [`free_one_names`] finds no name.
#[allow(clippy::needless_update)]
pub fn allocate_ones(
    target: &CreatureExport,
    existing: &HashSet<&str>,
    prefix: &str,
    mode: GraftConstants,
) -> Result<(Vec<String>, Vec<NeuronExport>), GraftHelperError> {
    let mut ones: Vec<String> = match mode {
        GraftConstants::PerPatch => Vec::new(),
        GraftConstants::Shared => target
            .neurons
            .iter()
            .filter(|n| {
                n.neuron_type == "constant" && n.bias == 1.0 && n.squash.is_none() && !n.is_frozen()
            })
            .map(|n| n.uuid.clone())
            .take(3)
            .collect(),
    };
    let mut new_constants = Vec::with_capacity(3 - ones.len());
    for name in free_one_names(existing, 3 - ones.len(), mode, prefix)? {
        new_constants.push(NeuronExport {
            id: None,
            neuron_type: "constant".into(),
            uuid: name.clone(),
            bias: 1.0,
            squash: None,
            ..Default::default()
        });
        ones.push(name);
    }
    Ok((ones, new_constants))
}

/// Clone `target` with `constants` listed ahead of its first non-constant
/// neuron, which is where `creature_validate` rule 11 requires them.
///
/// `target` must list its output neurons last, as [`crate::creature::outputs_are_last`]
/// checks.
pub fn with_constants(target: &CreatureExport, constants: Vec<NeuronExport>) -> CreatureExport {
    let first_output = target.neurons.len() - target.output;
    let first_hidden = target.neurons[..first_output]
        .iter()
        .position(|n| n.neuron_type != "constant")
        .unwrap_or(first_output);
    let mut creature = target.clone();
    creature
        .neurons
        .splice(first_hidden..first_hidden, constants);
    creature
}

/// Describes a patch as a post-order list of canonical [`IfNodeSpec`]s — a
/// child is described before the parent whose branch reads it.
struct Emitter<'a> {
    prefix: String,
    ones: RoleOnes,
    specs: Vec<IfNodeSpec>,
    counter: usize,
    input: usize,
    existing: &'a HashSet<&'a str>,
    /// Whether any emitted split kept an edge from `ones.condition` (Issue #150).
    condition_one_used: bool,
}

impl Emitter<'_> {
    fn fresh(&mut self, tag: &str) -> Result<String, Incompatibility> {
        self.fresh_marked(tag, "")
    }

    /// As [`Self::fresh`], with `suffix` appended after the counter. A split
    /// whose redundant zero edges were omitted carries them there (see
    /// [`crate::harvest::OMITTED_ZEROS_MARK`]).
    fn fresh_marked(&mut self, tag: &str, suffix: &str) -> Result<String, Incompatibility> {
        let uuid = format!("{}-{tag}{}{suffix}", self.prefix, self.counter);
        self.counter += 1;
        if self.existing.contains(uuid.as_str()) {
            return Err(refuse(format!("uuid `{uuid}` is already taken")));
        }
        Ok(uuid)
    }

    /// Source feeding a parent's branch: a leaf is `(role constant, weight =
    /// correction)`, a split is `(its IF neuron, 1.0)`. `positive` selects the
    /// constant so the two leaves of one `IF` never share a source.
    fn branch_source(
        &mut self,
        node: &Node,
        positive: bool,
    ) -> Result<(String, f64), Incompatibility> {
        match node {
            Node::Leaf { correction, slopes } => {
                if !slopes.is_empty() {
                    return Err(refuse(
                        "patch has a linear leaf, which this graft does not build",
                    ));
                }
                let one = if positive {
                    self.ones.positive.clone()
                } else {
                    self.ones.negative.clone()
                };
                Ok((one, f64::from(*correction)))
            }
            Node::Split { .. } => Ok((self.emit(node)?, 1.0)),
        }
    }

    /// Issue #150: the condition role's exact-zero Input/Constant edges that core
    /// reports redundant are not emitted, and `condition_one_used` records whether
    /// the condition constant survived so `graft` can skip an unused new one.
    fn emit(&mut self, node: &Node) -> Result<String, Incompatibility> {
        match node {
            Node::Leaf { .. } => Err(refuse("patch root is a bare leaf")),
            Node::Split {
                condition,
                left,
                right,
            } => {
                let (left_src, left_w) = self.branch_source(left, false)?;
                let (right_src, right_w) = self.branch_source(right, true)?;
                let mut seen = HashSet::new();
                let mut role: Vec<(String, f64, ZeroEdgeSource)> = Vec::new();
                for t in &condition.terms {
                    if t.neuron.is_some() {
                        return Err(refuse(
                            "patch reads a hidden neuron, which this graft does not build",
                        ));
                    }
                    if t.feature >= self.input {
                        return Err(refuse(format!(
                            "patch reads feature {} but the champion has {} inputs",
                            t.feature, self.input
                        )));
                    }
                    if !seen.insert(t.feature) {
                        return Err(refuse(format!(
                            "condition names feature {} twice; one term with the summed weight says the same thing",
                            t.feature
                        )));
                    }
                    role.push((
                        format!("input-{}", t.feature),
                        f64::from(t.weight),
                        ZeroEdgeSource::Input,
                    ));
                }
                // The split point rides as a weight on the condition constant:
                // Σ w·x − threshold > 0 ⇔ right.
                role.push((
                    self.ones.condition.clone(),
                    f64::from(-condition.threshold),
                    ZeroEdgeSource::Constant,
                ));
                // Issue #150: core decides which exact-zero edges are redundant,
                // so they are never built.
                let kinds: Vec<(ZeroEdgeSource, f64)> =
                    role.iter().map(|(_, w, k)| (*k, *w)).collect();
                let dropped = redundant_zero_role_edges(&kinds);
                // The omitted edges are the only part of the patch's identity
                // the graph no longer carries, so the node's name records them:
                // which terms (position, feature, sign of the zero) and a
                // negative-zero threshold. Harvest restores them and the id
                // check still decides whether the rebuild is the same patch.
                let mut omitted: Vec<String> = Vec::new();
                for (i, (source, weight, kind)) in role.iter().enumerate() {
                    if !dropped.contains(&i) {
                        continue;
                    }
                    let negative = weight.is_sign_negative();
                    if *kind == ZeroEdgeSource::Constant {
                        // The edge weight is `-threshold`: a negative zero
                        // threshold is a positive zero weight.
                        if !negative {
                            omitted.push("tm".to_string());
                        }
                    } else if let Some(feature) = source.strip_prefix("input-") {
                        omitted.push(format!("{i}{}{feature}", if negative { 'm' } else { 'p' }));
                    }
                }
                let suffix = if omitted.is_empty() {
                    String::new()
                } else {
                    format!(
                        "{}{}",
                        crate::harvest::OMITTED_ZEROS_MARK,
                        omitted.join("_")
                    )
                };
                let uuid = self.fresh_marked("if", &suffix)?;
                let mut spec = IfNodeSpec::new(uuid.clone(), 0.0);
                for (i, (source, weight, kind)) in role.into_iter().enumerate() {
                    if dropped.contains(&i) {
                        continue;
                    }
                    if kind == ZeroEdgeSource::Constant {
                        self.condition_one_used = true;
                    }
                    spec = spec.with_condition(source, weight);
                }
                spec = spec
                    .with_positive(right_src, right_w)
                    .with_negative(left_src, left_w);
                self.specs.push(spec);
                Ok(uuid)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::creature::{creature_checksum, validate_source_creature};
    use crate::fixtures::{clamped_output_creature, evolved_descendant, linear_hidden_creature};
    use crate::patch::{Condition, Provenance, Term};
    use neat_core::{compile_creature, creature_to_json};

    fn stump_patch() -> Patch {
        Patch::new(0, Node::stump(1, 0.5, 0.0, 0.25), Provenance::default())
    }

    fn applied(patch: &Patch, target: &CreatureExport) -> CreatureExport {
        match apply(patch, target).unwrap() {
            Application::Applied { creature, .. } => *creature,
            Application::AlreadyPresent => panic!("expected the patch to apply"),
        }
    }

    #[test]
    fn patch_applies_to_its_original_parent() {
        let parent = linear_hidden_creature(2.0);
        let out = applied(&stump_patch(), &parent);
        validate_source_creature(&out).unwrap();
        assert!(out.neurons.len() > parent.neurons.len());
        assert!(is_present(&stump_patch(), &out));
    }

    #[test]
    fn the_same_patch_applies_to_a_structurally_evolved_descendant() {
        // The fleet added `h2` while the patch was being discovered on the
        // parent. The patch still lands, and `h2` survives untouched — this is
        // the whole reason Rebase exists.
        let descendant = evolved_descendant(2.0, 0.5);
        let out = applied(&stump_patch(), &descendant);
        validate_source_creature(&out).unwrap();
        assert!(out.neurons.iter().any(|n| n.uuid == "h2"));
        assert!(
            out.synapses
                .iter()
                .any(|s| s.from_uuid == "h2" && s.to_uuid == "output-0" && s.weight == 1.0),
            "the unrelated fleet improvement must survive the rebase"
        );
    }

    #[test]
    fn an_already_present_patch_is_a_clean_no_op() {
        let parent = linear_hidden_creature(2.0);
        let once = applied(&stump_patch(), &parent);
        let neurons = once.neurons.len();
        assert_eq!(
            apply(&stump_patch(), &once).unwrap(),
            Application::AlreadyPresent
        );
        // Nothing was created on the second pass.
        assert_eq!(once.neurons.len(), neurons);
    }

    #[test]
    fn presence_survives_the_creature_being_evolved_further() {
        // A champion that carries the graft *and* has since grown is still
        // recognised: presence is a prefix scan, not a checksum comparison.
        let mut grafted = applied(&stump_patch(), &linear_hidden_creature(2.0));
        let out_index = grafted.neurons.len() - 1;
        grafted.neurons[out_index].bias += 0.01;
        assert!(is_present(&stump_patch(), &grafted));
    }

    #[test]
    fn provenance_tags_ride_on_the_new_structure() {
        let out = applied(&stump_patch(), &linear_hidden_creature(2.0));
        let prefix = stump_patch().uuid_prefix();
        assert!(
            out.neurons.iter().any(|n| n.uuid.starts_with(&prefix)),
            "grafted structure must carry the patch id that identifies it"
        );
    }

    #[test]
    fn a_feature_out_of_range_fails_closed_with_an_actionable_reason() {
        let parent = linear_hidden_creature(2.0); // 2 inputs
        let patch = Patch::new(0, Node::stump(9, 0.5, 0.0, 0.25), Provenance::default());
        let err = apply(&patch, &parent).unwrap_err();
        assert!(err.to_string().contains("feature 9"), "{err}");
        assert!(err.to_string().contains("2 inputs"), "{err}");
    }

    #[test]
    fn an_output_out_of_range_fails_closed() {
        let parent = linear_hidden_creature(2.0); // 1 output
        let patch = Patch::new(3, Node::stump(0, 0.5, 0.0, 0.25), Provenance::default());
        let err = apply(&patch, &parent).unwrap_err();
        assert!(err.to_string().contains("output 3"), "{err}");
    }

    #[test]
    fn a_bare_leaf_root_and_a_non_finite_leaf_fail_closed() {
        let parent = linear_hidden_creature(2.0);
        let leaf = Patch::new(0, Node::leaf(0.5), Provenance::default());
        assert!(
            apply(&leaf, &parent)
                .unwrap_err()
                .to_string()
                .contains("leaf")
        );

        let nan = Patch::new(0, Node::stump(0, 0.5, 0.0, f32::NAN), Provenance::default());
        assert!(
            apply(&nan, &parent)
                .unwrap_err()
                .to_string()
                .contains("non-finite")
        );
    }

    #[test]
    fn the_source_champion_is_never_modified() {
        let parent = linear_hidden_creature(2.0);
        let before = creature_to_json(&parent).unwrap();
        let _ = applied(&stump_patch(), &parent);
        assert_eq!(creature_to_json(&parent).unwrap(), before);
    }

    #[test]
    fn a_depth_two_tree_grafts_as_nested_if_nodes() {
        let root = Node::Split {
            condition: Condition::axis(0, 0.5),
            left: Box::new(Node::stump(1, 0.25, -0.1, 0.1)),
            right: Box::new(Node::stump(1, 0.75, 0.2, 0.3)),
        };
        let patch = Patch::new(0, root, Provenance::default());
        let out = applied(&patch, &linear_hidden_creature(2.0));
        validate_source_creature(&out).unwrap();
        let prefix = format!("{}-if", patch.uuid_prefix());
        assert_eq!(
            out.neurons
                .iter()
                .filter(|n| n.uuid.starts_with(&prefix))
                .count(),
            3,
            "a depth-2 tree is three IF nodes"
        );
    }

    #[test]
    fn an_oblique_condition_grafts_one_synapse_per_term() {
        let root = Node::Split {
            condition: Condition {
                terms: vec![Term::input(0, 0.5), Term::input(1, -1.0)],
                threshold: 0.0,
            },
            left: Box::new(Node::leaf(0.0)),
            right: Box::new(Node::leaf(0.4)),
        };
        let patch = Patch::new(0, root, Provenance::default());
        let out = applied(&patch, &linear_hidden_creature(2.0));
        validate_source_creature(&out).unwrap();
    }

    #[test]
    fn a_repeated_feature_in_one_condition_fails_closed() {
        let root = Node::Split {
            condition: Condition {
                terms: vec![Term::input(0, 0.5), Term::input(0, 0.25)],
                threshold: 0.0,
            },
            left: Box::new(Node::leaf(0.0)),
            right: Box::new(Node::leaf(0.4)),
        };
        let patch = Patch::new(0, root, Provenance::default());
        let err = apply(&patch, &linear_hidden_creature(2.0)).unwrap_err();
        assert!(err.to_string().contains("twice"), "{err}");
    }

    #[test]
    fn the_anchor_walk_steps_past_a_minimum_clamp() {
        let clamped = clamped_output_creature();
        let out = applied(&stump_patch(), &clamped);
        validate_source_creature(&out).unwrap();
        // The correction lands on the body behind the clamp, carrying 1/gain
        // so a leaf of `c` still moves the output by `c`.
        let root_edge = out
            .synapses
            .iter()
            .find(|s| s.to_uuid == "body" && s.from_uuid.starts_with("forest-"))
            .expect("the root attaches to the clamped body");
        assert!((root_edge.weight - 0.5).abs() < 1e-12, "{root_edge:?}");
    }

    fn creature_with_output_squash(squash: &str) -> CreatureExport {
        let mut c = clamped_output_creature();
        c.neurons.last_mut().unwrap().squash = Some(squash.to_string());
        c
    }

    /// `clamped_output_creature` with `squash` on the body behind the clamp.
    fn creature_with_body_squash(squash: &str) -> CreatureExport {
        let mut c = clamped_output_creature();
        let body = c.neurons.iter_mut().find(|n| n.uuid == "body").unwrap();
        body.squash = Some(squash.to_string());
        c
    }

    #[test]
    fn a_hard_tanh_behind_a_clamp_takes_the_correction_in_its_sum() {
        let parent = creature_with_body_squash("HARD_TANH");
        let unclamped = creature_with_body_squash("IDENTITY");
        let out = applied(&stump_patch(), &parent);
        validate_source_creature(&out).unwrap();
        let body = out.neurons.iter().find(|n| n.uuid == "body").unwrap();
        assert_eq!(body.squash.as_deref(), Some("HARD_TANH"));

        // The body's sum is read from the same graft on an IDENTITY body whose
        // clamp is lifted, then clamped by hand.
        let lift = |mut c: CreatureExport| {
            c.neurons.last_mut().unwrap().squash = Some("IDENTITY".into());
            c.synapses
                .retain(|s| s.to_uuid != "output-0" || s.from_uuid == "body");
            c
        };
        let mut sum_net = compile_creature(&lift(applied(&stump_patch(), &unclamped))).unwrap();
        let mut net = compile_creature(&lift(out)).unwrap();
        let mut parent_net = compile_creature(&lift(parent)).unwrap();
        let gain = resolve_anchor(&unclamped, "output-0").unwrap().gain as f32;
        let (mut moved, mut held) = (0, 0);
        for i in -20..=20 {
            for x1 in [-1.0_f32, 0.0, 0.4, 0.6, 1.0] {
                let x = [i as f32 / 10.0, x1];
                let sum = sum_net.activate(&x, 1)[0] / gain;
                let got = net.activate(&x, 1)[0];
                assert!((got - gain * sum.clamp(-1.0, 1.0)).abs() < 1e-5, "{x:?}");
                if (got - parent_net.activate(&x, 1)[0]).abs() > 1e-6 {
                    moved += 1;
                } else if sum.abs() > 1.0 {
                    held += 1;
                }
            }
        }
        assert!(moved > 0 && held > 0, "moved {moved}, held {held}");
    }

    #[test]
    fn other_squashes_behind_a_clamp_are_still_refused() {
        for squash in ["TANH", "LOGISTIC", "RELU"] {
            let refused = resolve_anchor(&creature_with_body_squash(squash), "output-0");
            let Err(GraftHelperError::NoAnchor(why)) = refused else {
                panic!("{squash} took a graft: {:?}", refused.map(|a| a.uuid));
            };
            assert!(why.contains(&format!("squashes with `{squash}`")), "{why}");
        }
    }

    #[test]
    fn a_mean_output_is_refused_as_an_unknown_squash() {
        // neat-core v0.45 removed `MEAN`, so it no longer parses at all.
        let mean = creature_with_output_squash("MEAN");
        assert_eq!(
            resolve_anchor(&mean, "output-0").err(),
            Some(GraftHelperError::UnknownSquash {
                uuid: "output-0".into(),
                name: "MEAN".into(),
                error: "Unknown squash function: MEAN".into(),
            })
        );
        let expected = Incompatibility::Precondition(
            "squash `MEAN` on `output-0`: Unknown squash function: MEAN".into(),
        );
        assert_eq!(graft_anchor(&mean, 0).unwrap_err(), expected);
        assert_eq!(apply(&stump_patch(), &mean).unwrap_err(), expected);
    }

    #[test]
    fn an_unparseable_squash_is_an_unknown_squash() {
        let bad = creature_with_output_squash("NOT-A-SQUASH");
        match resolve_anchor(&bad, "output-0").err() {
            Some(GraftHelperError::UnknownSquash { uuid, name, error }) => {
                assert_eq!(uuid, "output-0");
                assert_eq!(name, "NOT-A-SQUASH");
                assert!(!error.is_empty());
            }
            other => panic!("expected UnknownSquash, got {other:?}"),
        }
    }

    #[test]
    fn a_clamp_over_two_non_constant_sources_has_no_anchor() {
        let mut c = clamped_output_creature();
        c.neurons.insert(
            1,
            crate::fixtures::neuron("hidden", "other", 0.0, Some("IDENTITY")),
        );
        c.synapses
            .push(crate::fixtures::synapse("other", "output-0", 1.0));
        let expected = "`output-0` (`MINIMUM`) selects between two or more neurons; no one branch carries the correction";
        assert_eq!(
            resolve_anchor(&c, "output-0").err(),
            Some(GraftHelperError::NoAnchor(expected.into()))
        );
        assert_eq!(
            graft_anchor(&c, 0).unwrap_err(),
            Incompatibility::Precondition(expected.into())
        );
    }

    // `GraftHelperError::NoFreeName` has no test: `free_one_names` scans
    // `existing.len() + 2` rounds of three names each, so no finite `existing`
    // can occupy them all.

    #[test]
    fn two_patches_stack_and_produce_a_distinct_creature() {
        let parent = linear_hidden_creature(2.0);
        let a = stump_patch();
        let b = Patch::new(0, Node::stump(0, 0.1, 0.0, -0.05), Provenance::default());
        let once = applied(&a, &parent);
        let twice = applied(&b, &once);
        validate_source_creature(&twice).unwrap();
        assert!(is_present(&a, &twice) && is_present(&b, &twice));
        assert_ne!(
            creature_checksum(&once).unwrap(),
            creature_checksum(&twice).unwrap()
        );
        // The second graft reuses the shared bias-1 constants the first made.
        assert_eq!(
            twice
                .neurons
                .iter()
                .filter(|n| n.uuid.starts_with("forest-one-"))
                .count(),
            3
        );
    }

    #[test]
    fn the_relay_shape_is_available_for_older_runtimes() {
        // An IF anchor: graft once with the typed pair, then re-graft a second
        // patch onto the result using the relay shape, which lands on the IF
        // node chain the first graft created.
        let parent = linear_hidden_creature(2.0);
        let out = applied(&stump_patch(), &parent);
        let second = Patch::new(0, Node::stump(0, 0.9, 0.0, 0.02), Provenance::default());
        let relayed = apply_with(
            &second,
            &out,
            GraftOptions {
                constants: GraftConstants::PerPatch,
                if_correction: IfCorrection::Relay,
            },
        )
        .unwrap();
        validate_source_creature(relayed.creature().unwrap()).unwrap();
    }

    #[test]
    fn the_result_compiles_under_neat_ai_core() {
        let out = applied(&stump_patch(), &evolved_descendant(2.0, 0.5));
        compile_creature(&out).unwrap();
    }

    /// Synapses feeding the one IF node `patch` grafted (Issue #150).
    fn into_if<'a>(out: &'a CreatureExport, patch: &Patch) -> Vec<&'a neat_core::SynapseExport> {
        let prefix = format!("{}-if", patch.uuid_prefix());
        let ifs: Vec<&str> = out
            .neurons
            .iter()
            .filter(|n| n.uuid.starts_with(&prefix))
            .map(|n| n.uuid.as_str())
            .collect();
        assert_eq!(ifs.len(), 1, "{ifs:?}");
        out.synapses
            .iter()
            .filter(|s| s.to_uuid == ifs[0])
            .collect()
    }

    fn zero_stump(left: f32, right: f32) -> Patch {
        Patch::new(0, Node::stump(1, 0.0, left, right), Provenance::default())
    }

    #[test]
    fn a_zero_threshold_emits_no_zero_condition_edge_and_no_dead_constant() {
        let parent = linear_hidden_creature(2.0);
        let patch = zero_stump(-0.1, 0.25);
        let Application::Applied {
            creature,
            added_uuids,
            ..
        } = apply(&patch, &parent).unwrap()
        else {
            panic!("expected the patch to apply");
        };
        let out = *creature;
        validate_source_creature(&out).unwrap();
        assert!(
            !out.synapses
                .iter()
                .any(|s| s.from_uuid == "forest-one-a" || s.weight == 0.0),
            "no zero or condition-constant edge: {:?}",
            out.synapses
        );
        assert!(!out.neurons.iter().any(|n| n.uuid == "forest-one-a"));
        assert_eq!(added_uuids.len(), 3, "{added_uuids:?}");
        assert!(added_uuids.contains(&"forest-one-b".to_string()));
        assert!(added_uuids.contains(&"forest-one-c".to_string()));
        assert_eq!(
            out.neurons.len(),
            parent.neurons.len() + 3,
            "two role constants and the IF node only"
        );
        let mut net = compile_creature(&out).unwrap();
        for (x0, x1, c) in [
            (0.5_f32, -1.0_f32, -0.1_f32),
            (0.5, 0.0, -0.1),
            (-0.5, 0.001, 0.25),
            (1.5, 2.0, 0.25),
        ] {
            let expected = 2.0 * x0 + c;
            let got = net.activate(&[x0, x1], 1)[0];
            assert!(
                (got - expected).abs() < 1e-5,
                "x=({x0},{x1}): {got} vs {expected}"
            );
        }
    }

    /// Forests Issue #176: a frozen bias-1 constant is not reused as a shared
    /// source (the graft would add a synapse to it); a fresh `forest-one-*`
    /// constant is created instead. The unfrozen control is reused.
    #[test]
    fn a_frozen_constant_is_not_reused_as_a_shared_source() {
        let with_one = |frozen: Option<bool>| {
            let mut base = crate::fixtures::identity_creature(2, 1);
            let mut one = crate::fixtures::neuron("constant", "champion-one", 1.0, None);
            one.frozen = frozen;
            base.neurons.insert(0, one);
            base.synapses
                .push(crate::fixtures::synapse("champion-one", "output-0", 0.1));
            crate::creature::sort_synapses_canonically(&mut base);
            base
        };
        let outgoing = |c: &CreatureExport| {
            c.synapses
                .iter()
                .filter(|s| s.from_uuid == "champion-one")
                .count()
        };
        let patch = Patch::new(0, Node::stump(1, 0.5, -0.05, 0.07), Provenance::default());

        let frozen = with_one(Some(true));
        let out = applied(&patch, &frozen);
        assert_eq!(
            outgoing(&out),
            outgoing(&frozen),
            "frozen constant gained a synapse"
        );
        let created = out
            .neurons
            .iter()
            .filter(|n| n.uuid.starts_with("forest-one-"))
            .count();
        assert_eq!(created, 3, "a fresh forest-one-* trio is created");

        let control = with_one(None);
        let out = applied(&patch, &control);
        assert!(
            outgoing(&out) > outgoing(&control),
            "unfrozen constant is reused"
        );
        let new_ones = |c: &CreatureExport| {
            c.neurons
                .iter()
                .filter(|n| n.uuid.starts_with("forest-one-"))
                .count()
        };
        assert_eq!(new_ones(&out), 2, "one of the three is the reused constant");
    }

    #[test]
    fn graft_constants_serialise_in_kebab_case() {
        assert_eq!(
            serde_json::to_string(&GraftConstants::Shared).unwrap(),
            r#""shared""#
        );
        assert_eq!(
            serde_json::to_string(&GraftConstants::PerPatch).unwrap(),
            r#""per-patch""#
        );
        assert_eq!(
            serde_json::from_str::<GraftConstants>(r#""per-patch""#).unwrap(),
            GraftConstants::PerPatch
        );
    }

    /// A patch labelled version 1 that carries a v2 field is refused, never
    /// grafted with the field ignored; without the field it grafts.
    #[test]
    fn a_version_2_shape_labelled_version_1_is_refused() {
        use crate::patch::{Attach, BranchRole};
        let target = linear_hidden_creature(2.0);
        let plain = stump_patch();
        assert!(apply(&plain, &target).is_ok());

        let mut parented = plain.clone();
        parented.parent = Some(Attach {
            uuid: "x".into(),
            role: BranchRole::Positive,
        });
        let mut linear = plain.clone();
        if let Node::Split { left, .. } = &mut linear.root {
            **left = Node::linear_leaf(0.0, vec![(0, 0.5)]);
        }
        let mut hidden = plain.clone();
        if let Node::Split { condition, .. } = &mut hidden.root {
            condition.terms = vec![Term::hidden("h", 1.0)];
        }
        for p in [parented, linear, hidden] {
            assert_eq!(p.version, 1);
            let err = apply(&p, &target).unwrap_err();
            assert!(
                matches!(&err, Incompatibility::Precondition(m) if m.contains("needs format version 2")),
                "{err:?}"
            );
        }
    }

    #[test]
    fn a_zero_threshold_leaves_champion_owned_constants_untouched() {
        let parent = linear_hidden_creature(2.0);
        let first = applied(&stump_patch(), &parent);
        let constants = |c: &CreatureExport| {
            c.neurons
                .iter()
                .filter(|n| n.neuron_type == "constant")
                .cloned()
                .collect::<Vec<_>>()
        };
        let before = constants(&first);
        assert_eq!(before.len(), 3);
        let patch = zero_stump(-0.1, 0.25);
        let out = applied(&patch, &first);
        validate_source_creature(&out).unwrap();
        assert_eq!(constants(&out), before);
        let edges = into_if(&out, &patch);
        assert!(edges.iter().all(|s| s.from_uuid != "forest-one-a"));
        assert!(edges.iter().all(|s| s.weight != 0.0));
    }

    #[test]
    fn a_zero_term_weight_beside_a_live_term_is_not_emitted() {
        let root = Node::Split {
            condition: Condition {
                terms: vec![Term::input(0, 0.5), Term::input(1, 0.0)],
                threshold: 0.3,
            },
            left: Box::new(Node::leaf(-0.1)),
            right: Box::new(Node::leaf(0.4)),
        };
        let patch = Patch::new(0, root, Provenance::default());
        let out = applied(&patch, &linear_hidden_creature(2.0));
        validate_source_creature(&out).unwrap();
        let edges = into_if(&out, &patch);
        assert!(edges.iter().all(|s| s.from_uuid != "input-1"), "{edges:?}");
        assert!(edges.iter().any(|s| s.from_uuid == "input-0"));
        assert!(
            edges
                .iter()
                .any(|s| s.from_uuid == "forest-one-a" && (s.weight + 0.3).abs() < 1e-6)
        );
    }

    #[test]
    fn an_all_zero_condition_keeps_one_condition_edge() {
        let root = Node::Split {
            condition: Condition {
                terms: vec![Term::input(0, 0.0)],
                threshold: 0.0,
            },
            left: Box::new(Node::leaf(-0.1)),
            right: Box::new(Node::leaf(0.4)),
        };
        let patch = Patch::new(0, root, Provenance::default());
        let out = applied(&patch, &linear_hidden_creature(2.0));
        validate_source_creature(&out).unwrap();
        let edges = into_if(&out, &patch);
        let from_condition: Vec<_> = edges
            .iter()
            .filter(|s| s.from_uuid == "input-0" || s.from_uuid == "forest-one-a")
            .collect();
        assert_eq!(from_condition.len(), 1, "{edges:?}");
        assert_eq!(from_condition[0].from_uuid, "forest-one-a");
        assert!(out.neurons.iter().any(|n| n.uuid == "forest-one-a"));
    }

    #[test]
    fn a_zero_leaf_keeps_its_required_branch_edge() {
        let patch = zero_stump(0.0, 0.25);
        let out = applied(&patch, &linear_hidden_creature(2.0));
        validate_source_creature(&out).unwrap();
        let edges = into_if(&out, &patch);
        assert!(
            edges
                .iter()
                .any(|s| s.from_uuid == "forest-one-c" && s.weight == 0.0),
            "{edges:?}"
        );
        assert!(
            edges
                .iter()
                .any(|s| s.from_uuid == "forest-one-b" && s.weight == 0.25)
        );
    }
}
