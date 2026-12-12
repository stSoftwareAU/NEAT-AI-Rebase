## Summary

Rebase structural edits no longer emit redundant exact-zero synapses. NEAT-AI-core moves to v0.37.4, which carries the released #908 "no zero manufacture" cleanup contract. Every Ockham removal now runs core's role-aware exact zero-weight pruning (`prune_zero_weight_synapses`, core #893) once, before core's `PostPrune` cleanup (core #894). The forest graft asks core's producer decision (`redundant_zero_role_edges`) which exact-zero condition edges are redundant, and never builds them. A Rebase-side performance test is still missing (see Acceptance Criteria). Part of #150.

## Spec

### Intent and Rationale

- Core's `collapse_identity_target` merges `a·b` into a parallel edge with no zero guard. Rebase called core cleanup only when the edit left dead or orphaned structure. So an exact cancellation, a signed `-0.0` bypass or a product that underflows to `0.0` reached the scorer as a zero-weight synapse. The fix calls core's existing exact rule rather than adding a local epsilon or a second graph rewrite.
- A forest split with threshold `0.0` emitted a `-0.0` condition-constant edge beside its input terms. Core's #893 producer decision exists for exactly this case: Forests grafting calls it before emitting, so the redundant edge is never built.

### Essential Design Decisions

- **One finalisation per completed edit, before any naming or scoring.** `ockham::cleanup_cascade` runs the zero prune, then the existing refusals walk, then `PostPrune` only when something is dead or orphaned. It runs before `retire_folded_hidden_ids`, validation, checksum and scoring. Singles, prefixes and the bundle are all built through the adapter, so every exported candidate goes through this path.
- **The prune covers the whole edited creature.** A redundant exact zero the champion already carried is removed too, which is still core's exact rule. Core keeps the zeros that matter: a role's last edge, zero terms into `MINIMUM`/`MAXIMUM`/`MEAN`, and an output or read-late neuron's last inbound edge. A non-finite product fails closed (`Refusal::Invalid`) rather than letting core's repair branch drop it silently.
- **No near-zero policy here.** A tiny non-zero weight such as `1e-40` is kept for the authoritative scorer. A weight that is non-zero in `f64` but would round to zero in `f32` is likewise kept. Core decides "exactly zero", and score-gated near-zero pruning belongs to core #895.
- **Harvest reads an omitted condition constant as threshold `0.0`.** That is exactly the value the omitted `-0.0` edge contributed, and it keeps the graft→harvest round trip working. The reconstruction id-hash check still rejects a misattributed patch. A forest graft that drops a zero *term* beside a live term cannot be harvested back under the same id; it is skipped with a reason rather than misattributed.

### Undiscoverable Facts

- Intent revalidation: review — reviewed Develop@918728ccb26e — since 2026-12-05T00:34:26Z (issue opened) — 2 overlapping, 0 cited by an owner, 0 delivered by this issue. Classification: **actionable**. #156 and #157 moved `add_or_merge`, the issue's cited lines, into core's `collapse_identity_target` and `ablate_mean_target`. I read the released core source at v0.31.12 and v0.37.4: the unguarded `existing.weight += added` is still there and unchanged. The defect therefore survived those commits.
- Core #908 shipped in NEAT-AI-core v0.34.0 (PR #935, "Rust compaction must never create zero-weight synapses"). The newest release, v0.37.4, also changes Safe compaction so it folds an IDENTITY relay on its own. That is why the #144 compat fixture's `h_keep` is now `TANH`.

## Evidence

Backend/CLI change; no UI files are touched. Evidence is the tests below and the quality gate.

```mermaid
flowchart LR
    E[Ockham edit: ablate_mean_target / collapse_identity_target] --> Z[core prune_zero_weight_synapses<br/>once per edit]
    Z -->|non-finite weight| R[fail closed]
    Z --> W{dead or orphaned?}
    W -->|yes| P[core compact_creature PostPrune]
    W -->|no| U
    P --> U[retire folded ids, validate]
    U --> C[checksum → cohort → scorer]
    F[Forest emitter] --> D[core redundant_zero_role_edges<br/>per condition role] --> G[graft_if_nodes] --> C
```

## Acceptance Criteria

- **missing** — "Test ... performance" — reason: no Rebase-side deterministic work-count or benchmark test was added. Rebase calls core's linear `prune_zero_weight_synapses` once per completed edit, with no corpus scan and no per-edge call, and the linear-cost contract is core #908's. A Rebase test that counts that work is still to do.

## Standards Review

<!-- vibe-standards-review inputs="diff+CODING-STANDARDS.md" -->

- **violation** — CONTRIBUTING "Dependencies": the `neat-core` pin is meant to move through `scripts/family-pins.sh` in the version-increment job — evidence: `rebase/Cargo.toml:29` — reason: required by #150 (the issue requires the released core #908 contract, which only exists from v0.34.0; the tag and `Cargo.lock` match what `family-pins.sh` would write)
- **clean** — the repository has no CODING-STANDARDS.md, so the review used CONTRIBUTING.md and README conventions. It checked: docs on new items; comments that give the reason; behaviour-named tests; the scorer having the final say (residue kept); the champion never being modified; idempotence; failing closed on non-finite weights; no missing test anchors; no workflow changes; docs matching the code. None of the repository's rules is marked review-only. Optional notes: harvest's loosened condition-constant refusal (recorded above), and a cosmetic line break in `docs/enhancement-format.md`.

## Test Plan

- `rebase/src/ockham.rs` (new unit tests):
  - Failed against the unfixed adapter, as observed by the executor before the fix, and pass now: `exact_cancellation_leaves_no_zero_edge`, `negative_zero_incoming_edge_emits_no_bypass`, `underflowing_product_emits_no_zero_edge`, `cancelled_feeder_cascades_through_core_cleanup` (orphan cascade, removed UUIDs, unchanged predictions), `overflowing_product_fails_closed` (refusal, champion unchanged) and `repeated_application_is_byte_identical_and_already_pruned`.
  - Expected green on base, because they pin behaviour the fix must keep: `small_non_zero_residue_is_kept` and `a_required_zero_is_preserved` (an output's last inbound zero).
- `rebase/src/forest.rs` (new unit tests):
  - Failed before the change: `a_zero_threshold_emits_no_zero_condition_edge_and_no_dead_constant`, `a_zero_threshold_leaves_champion_owned_constants_untouched`, `a_zero_term_weight_beside_a_live_term_is_not_emitted` and `an_all_zero_condition_keeps_one_condition_edge`.
  - Green before and after: `a_zero_leaf_keeps_its_required_branch_edge` (a required IF role is kept).
- `rebase/src/harvest.rs` (new unit tests): `a_zero_threshold_stump_grafted_without_its_constant_edge_round_trips` failed before the harvest change ("no condition constant") and passes now. `a_branch_with_no_condition_terms_is_refused` pins an existing refusal.
- Edited existing test `rebase/tests/compaction_compat.rs`: only the fixture changed. `h_keep` is now `TANH`, because core v0.37.4's Safe compaction folds an IDENTITY relay itself, so the precondition `carries(&compacted, "h_keep")` failed after the bump. Every assertion is kept: replay onto a compacted champion, idempotence, byte-identical replay, and `PostPrune` `NoOp` on the replay. All four tests pass.
- `cargo test -p neat-ai-rebase`: 390 passed, 0 failed. `cargo clippy --all-targets -- -D warnings`: clean.
- `./quality.sh < /dev/null` was run on the final head and passed ("All quality checks passed!").

**Not done or not checked:**
- No Rebase-side performance test (see Acceptance Criteria).
- The pre-fix red runs were observed by the executor sub-agents, not re-run separately by me.
- The Spec reviewer was not dispatched, because the issue has no acceptance-criteria heading.
- The first Standards reviewer dispatch failed with an API rate limit (HTTP 429); the retry above completed.

🤖 Generated with [Claude Code](https://claude.com/claude-code)
