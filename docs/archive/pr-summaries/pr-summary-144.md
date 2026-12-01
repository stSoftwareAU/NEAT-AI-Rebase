# PR summary — Issue #144

## Summary

Rebase's Ockham replay cleanup now calls NEAT-AI-core's shared compaction API. Rebase no longer has its own copy. `scripts/family-pins.sh` moved the `neat-core` pin from `v0.25.2` (the base's pin after #145) to the released `v0.27.2`, which ships `compact_creature` (NEAT-AI-core#779, closed). `cleanup_cascade` in `rebase/src/ockham.rs` now calls `compact_creature` in `CompactMode::PostPrune`. Its hand-rolled dead-structure sweep and orphan fold, `first_dead_non_output` and `first_hidden_without_incoming`, are deleted. The old cascade's refusals are kept as a Rebase-side pre-check, `require_cleanup_replayable`, which also decides whether there is anything for core to clean. A new test file covers replay with creatures from old and new producers. Closes #144.

Inventory of the replay and re-entry paths:

| Path | File | Compaction or cleanup before | After |
| --- | --- | --- | --- |
| Ockham `meanAblation` replay | `rebase/src/ockham.rs` (`ablate_mean`) | Rebase's own whole-creature `cleanup_cascade` | core `compact_creature` `PostPrune` |
| Ockham `identityCollapse` replay | `rebase/src/ockham.rs` (`collapse_identity`) | the same `cleanup_cascade` | core `compact_creature` `PostPrune` |
| Forest patch replay / re-entry | `rebase/src/forest.rs` | none | unchanged, no compaction added |
| Harvest, scorer, engine, CLI, report | `rebase/src/harvest.rs`, `scorer.rs`, `engine.rs`, `cli.rs`, `report.rs` | none | unchanged |

## Spec

### Intent and Rationale

- The removed `cleanup_cascade` scanned the whole creature to a fixed point: it removed non-output neurons with no outward edge and folded hidden neurons with no inward edge into downstream biases. Core's `PostPrune` mode ("cleanup alone, for a creature some other pass already pruned") does that cleanup too, so the parent issue's single-implementation rule moves it to core. Core's cleanup is **not** identical to the old cascade; the differences are listed under Behaviour changes below.
- Both replay call sites already ran cleanup, so this replaces existing cleanup calls. No production path that did not clean up before now calls core.

### Essential Design Decisions

- The replay preconditions stay in Rebase and fail closed before core is called. At the removed neuron: hidden target only, finite mean, no typed synapse incident to the transform, no aggregate neuron or downstream neighbour, no self-loop. At every hidden neuron the removal leaves without an inward synapse, `require_cleanup_replayable` walks the cleanup on a scratch copy to a fixed point. It refuses an aggregate orphan, an orphan whose constant value is not finite, a typed outward synapse, and an aggregate downstream neighbour, exactly as the old cascade did. The bias fold of the removed neuron and the `validate_creature` check after cleanup also stay in Rebase.
- Core is called only when that walk finds dead or orphaned structure. A removal that leaves nothing to clean returns the rest of the champion untouched, including constants. This keeps the old result for `collapse_identity` and `ablate_mean` in the common case.
- When core refuses, the replay fails closed with the new `Refusal::Cleanup` ("core cleanup refused the candidate: …"). It never falls back to a local rule.
- `PostPrune` uses core's default `IF` repair, `Downgrade`. It cannot fire on a Rebase replay, because typed synapses incident to the removed neuron and to any orphan are refused before cleanup runs.

### Behaviour changes when core cleanup runs

These apply only to a replay whose removal leaves something dead or orphaned:

- An orphaned hidden neuron is folded into a bias-1 support constant (an existing one where there is one) with rescaled outward weights, not into downstream biases. Example, pinned by a test: with `one -> h_z` 0.5 and an orphaned `h_o` (TANH, bias 0.7 after the fold), the result has `one -> h_z` = 0.5 + tanh(0.7) and `h_z`'s bias unchanged. The old cascade added tanh(0.7) to `h_z`'s bias instead.
- Core canonicalises constant support over the **whole** champion, including constants the removal never touched. Every constant is rescaled to bias 1 and its outward weights absorb the old bias (`c_k` bias 0.4, `c_k -> h_b` 0.3 becomes bias 1, weight 0.12). Constants beyond core's cap of three are merged, and each merged constant appears in `removed_uuids` (for example `["h_a", "c4", "h_o"]`).
- Core evaluates the orphan's squash in f32, and the constant rescale is exact only in real arithmetic, so the replayed output can differ from what the old cascade produced by about an f32 ulp. Tests compare activations within 1e-5.
- The authoritative scorer still decides adoption, so that gate is unchanged. `docs/enhancement-format.md` ("Cleanup after the removal") and `docs/failure-model.md` now describe this.

### Undiscoverable Facts

- NEAT-AI-Ockham's producer side differs by strategy. Mean ablation goes through core `prune_neuron` (core cleanup). Identity collapse still uses Ockham's local `ablation::cleanup_cascade`, which NEAT-AI-Ockham#295 leaves open (Ockham PR #297). A replayed identity collapse that leaves dead or orphaned structure is therefore in core's canonical form, which can differ in representation from what the producer wrote.
- `v0.27.2` is the newest `neat-core` release tag (2026-12-01), and `family-pins.sh` resolved it.

## Evidence

Backend/library change; no UI files touched.

```mermaid
flowchart LR
    E[Ockham removal enhancement] --> P{preconditions\nRebase-owned}
    P -- refuse --> I[Incompatible, fail closed]
    P -- pass --> T[fold + remove neuron]
    T --> R{orphan / dead walk\nRebase-owned}
    R -- refuse --> I
    R -- nothing to clean --> V
    R -- work --> C["core compact_creature\nPostPrune"]
    C -- CompactError --> I
    C -- report --> V[validate_creature]
    V --> S[authoritative scorer decides]
```

- `./quality.sh < /dev/null` on the earlier code commit: exit 0. After the pre-check and the new tests: `cargo clippy --offline --all-targets -p neat-ai-rebase -- -D warnings` is clean and `cargo test --offline -p neat-ai-rebase --no-fail-fast` passes 354 tests, 0 failed, including 167 lib tests. The worker re-runs `quality.sh`.

## Test Plan

- Existing suites pass with no assertion edited: `--lib` (Ockham adapter tests such as `mean_ablation_reproduces_the_expected_transformation`, `the_cascade_takes_structure_the_removal_left_dead` and `removed_uuids_report_the_cascade_too`), `rebase/tests/ockham_reentry.rs`, `rebase/tests/forest_reentry.rs`, `rebase/tests/race_conditions.rs` and `rebase/tests/result_messages.rs`. They pin patch identity, replay, reports, scorer acceptance and idempotence across the swap.
- Added behaviour tests through `ockham::apply` in `rebase/src/ockham.rs`, each of which fails against the deleted cascade or without the new pre-check:
  - `an_orphan_beside_an_existing_constant_folds_into_its_weight_not_a_bias`: `one -> h_z` becomes 0.5 + tanh(0.7), `h_z`'s bias stays 0.1, `removed_uuids` is `["h_a", "h_o"]`, and the activation matches the parent with `h_a` at its mean.
  - `core_cleanup_rescales_a_non_unit_constant_it_did_not_need_to_touch`: `c_k` becomes bias 1 and `c_k -> h_b` 0.12, and the activation matches within 1e-5.
  - `core_cleanup_merges_constants_beyond_its_cap_and_reports_them`: four constants become `c1`, `c2`, `c3`, `c4` is folded into `c1`, and `removed_uuids` is `["h_a", "c4", "h_o"]`.
  - `a_removal_that_leaves_nothing_to_clean_keeps_every_constant_untouched`: for both `meanAblation` and `identityCollapse`, an unrelated `c_k` keeps bias 0.4 and weight 0.3. This covers the `collapse_identity` caller.
  - `an_orphan_with_a_typed_outward_synapse_fails_closed` and `an_orphan_feeding_an_aggregate_neuron_fails_closed`: the refusals the old cascade had still fire.
  - Red check: with `require_cleanup_replayable` short-circuited to "always clean", the last three fail. The first three assert core's form (constant weight, rescale, merge), which the deleted cascade never wrote.
- `an_orphaned_hidden_left_by_the_removal_is_folded_by_core_cleanup` (added earlier on this branch): a removal orphans a TANH hidden neuron. The test asserts that the result validates, `h_a` is reported first, `removed_uuids` agrees with the neurons dropped, and the replay computes `x + 2·tanh(0.8) + 0.1`. It is a behaviour pin that both cleanups satisfy.
- Added `rebase/tests/compaction_compat.rs`, covering creatures from old and new producers:
  - `an_old_removal_replays_onto_a_core_compacted_champion`: a removal filed against an uncompacted ancestor applies to a champion compacted by core's Safe mode, and replaying it again is `AlreadyPresent`.
  - `a_neuron_core_compaction_already_removed_is_already_incorporated`: a UUID that core compaction dropped is `AlreadyPresent`, not an error.
  - `a_replayed_removal_is_deterministic_and_already_compact`: two replays of the same removal give byte-identical JSON, and the result is already at core's fixed point (`PostPrune` returns `NoOp`).
  - `a_forest_patch_replays_onto_a_core_compacted_champion`: a Forest patch applies to a compacted champion, the champion's own work survives, and re-applying is `AlreadyPresent`.
- Not done:
  - No benchmark: this PR adds no new compaction work.
  - No scorer run against private champions.
  - Remaining risk: identity-collapse replays that leave something to clean now use core's form while the Ockham producer still uses its local cascade (see Undiscoverable Facts).
