# PR summary — Issue #144

## Summary

Rebase's Ockham replay cleanup now calls NEAT-AI-core's shared compaction API. Rebase no longer has its own copy. `scripts/family-pins.sh` moved the `neat-core` pin from `v0.23.7` to the released `v0.27.2`, which ships `compact_creature` (NEAT-AI-core#779, closed). `cleanup_cascade` in `rebase/src/ockham.rs` now calls `compact_creature` in `CompactMode::PostPrune`. Its hand-rolled dead-structure sweep and orphan fold, `first_dead_non_output` and `first_hidden_without_incoming`, are deleted. A new test file covers replay with creatures from old and new producers. Closes #144.

Inventory of the replay and re-entry paths:

| Path | File | Compaction or cleanup before | After |
| --- | --- | --- | --- |
| Ockham `meanAblation` replay | `rebase/src/ockham.rs` (`ablate_mean`) | Rebase's own whole-creature `cleanup_cascade` | core `compact_creature` `PostPrune` |
| Ockham `identityCollapse` replay | `rebase/src/ockham.rs` (`collapse_identity`) | the same `cleanup_cascade` | core `compact_creature` `PostPrune` |
| Forest patch replay / re-entry | `rebase/src/forest.rs` | none | unchanged, no compaction added |
| Harvest, scorer, engine, CLI, report | `rebase/src/harvest.rs`, `scorer.rs`, `engine.rs`, `cli.rs`, `report.rs` | none | unchanged |

## Spec

### Intent and Rationale

- The removed `cleanup_cascade` scanned the whole creature to a fixed point: it removed non-output neurons with no outward edge and folded hidden neurons with no inward edge. That is the same contract as core's `PostPrune` mode ("cleanup alone, for a creature some other pass already pruned"), so this was a duplicate of a core rule. The parent issue requires a single implementation.
- Both replay call sites already ran cleanup, so this replaces existing cleanup calls. No production path that did not compact before gained a compaction call.

### Essential Design Decisions

- The replay preconditions stay in Rebase and still fail closed before core is called: hidden target only, finite mean, no typed synapse incident to the transform, no aggregate neuron or downstream neighbour, and no self-loop. So are the bias fold of the removed neuron and the `validate_creature` check after cleanup. Core only does the cleanup that follows.
- When core refuses, the replay fails closed with the new `Refusal::Cleanup` ("core cleanup refused the candidate: …"). It never falls back to a local rule.
- An orphaned hidden neuron is now folded into a bias-1 support constant with rescaled outward weights (core's form), not into downstream biases. Both forms are exact, but the replayed creature differs from what the old Rebase cascade wrote. The authoritative scorer still decides adoption, so that gate is unchanged.
- `PostPrune` uses core's default `IF` repair, `Downgrade`. It cannot fire on a Rebase replay, because typed synapses incident to the removed neuron are refused before cleanup runs.

### Undiscoverable Facts

- NEAT-AI-Ockham's producer side differs by strategy. Mean ablation goes through core `prune_neuron` (core cleanup). Identity collapse still uses Ockham's local `ablation::cleanup_cascade`, which NEAT-AI-Ockham#295 leaves open (Ockham PR #297). A replayed identity collapse is therefore in core's canonical form, which can differ in representation from what the producer wrote.
- `v0.27.2` is the newest `neat-core` release tag (2026-12-01), and `family-pins.sh` resolved it.

## Evidence

Backend/library change; no UI files touched.

```mermaid
flowchart LR
    E[Ockham removal enhancement] --> P{preconditions\nRebase-owned}
    P -- refuse --> I[Incompatible, fail closed]
    P -- pass --> T[fold + remove neuron]
    T --> C["core compact_creature\nPostPrune"]
    C -- CompactError --> I
    C -- report --> V[validate_creature]
    V --> S[authoritative scorer decides]
```

- `./quality.sh < /dev/null` on the final code commit: exit 0, "All quality checks passed!". 348 tests passed, 0 failed, including 161 lib tests.

## Test Plan

- Existing suites pass with no assertion edited: `--lib` (Ockham adapter tests such as `mean_ablation_reproduces_the_expected_transformation`, `the_cascade_takes_structure_the_removal_left_dead` and `removed_uuids_report_the_cascade_too`), `rebase/tests/ockham_reentry.rs`, `rebase/tests/forest_reentry.rs`, `rebase/tests/race_conditions.rs` and `rebase/tests/result_messages.rs`. They pin patch identity, replay, reports, scorer acceptance and idempotence across the swap.
- Added `rebase/src/ockham.rs::tests::an_orphaned_hidden_left_by_the_removal_is_folded_by_core_cleanup`. A removal orphans a TANH hidden neuron. The test asserts that the result validates, that `h_a` is gone and is reported first, that `removed_uuids` agrees with the neurons actually dropped, and that the replay computes `x + 2·tanh(0.8) + 0.1` at three inputs. It pins behaviour that both the old and new cleanup preserve, so it is expected to pass on base as well. It is a behaviour pin, not a red/green regression test.
- Added `rebase/tests/compaction_compat.rs`, covering creatures from old and new producers:
  - `an_old_removal_replays_onto_a_core_compacted_champion`: a removal filed against an uncompacted ancestor applies to a champion compacted by core's Safe mode, and replaying it again is `AlreadyPresent`.
  - `a_neuron_core_compaction_already_removed_is_already_incorporated`: a UUID that core compaction dropped is `AlreadyPresent`, not an error.
  - `a_replayed_removal_is_deterministic_and_already_compact`: two replays of the same removal give byte-identical JSON, and the result is already at core's fixed point (`PostPrune` returns `NoOp`).
  - `a_forest_patch_replays_onto_a_core_compacted_champion`: a Forest patch applies to a compacted champion, the champion's own work survives, and re-applying is `AlreadyPresent`.
- Not done:
  - No benchmark: this PR adds no new compaction work.
  - No scorer run against private champions.
  - Remaining risk: identity-collapse replays now use core's form while the Ockham producer still uses its local cascade (see Undiscoverable Facts).
