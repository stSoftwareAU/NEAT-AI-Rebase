## Summary

Bound the release job to the existing `production` Environment so its
`Develop`-only branch policy governs publication. Added job-scoped validation
and updated the release documentation. Closes #170.

## Spec

### Intent and Rationale

- The release job previously had no Environment binding. Naming `production`
  attaches the existing policy without changing how releases are created.

### Essential Design Decisions

- Publication remains a push to `Develop` touching `rebase/Cargo.toml`.
  `GH_TOKEN` uses `secrets.GITHUB_TOKEN`; the job requests `contents: write`
  and no `id-token` permission. No external OIDC trust change or tag-trigger
  migration is needed.
- Preserve the action pin, checkout credential setting, concurrency, version
  reader, existing-release no-op, incomplete-release recovery and `notify`
  dependency. Only the `release` job gains an Environment binding.
- Reuse the trigger reader's block-mapping logic for job-scoped validation.
  Literal and named Environment forms are supported; expressions, flow mappings
  and unsupported scalar layouts fail closed. Actionlint validates workflow YAML.
- Add no reviewer, wait timer, approval step or post-deployment acceptance gate.

### Undiscoverable Facts

- Intent revalidation: clear — reviewed Develop@bc4b514ed8df — since 2026-12-21T06:30:05Z (issue opened) — 0 overlapping, 0 cited by an owner, 0 delivered by this issue
  Classification: **actionable**. The implementation base is that reviewed head;
  `INTENT.md` is absent locally and the GitHub contents API returns 404.
- The existing Environment's `Develop` restriction and absence of required
  reviewers or wait timers are rollout facts supplied by the issue, not live
  enforcement observations from this run.
- The issue reserves post-deployment success/refusal observations for
  stSoftwareAU/VibeCoder#6003, outside this code change.

## Evidence

- #170: Bind deployment jobs to the default-branch-only production Environment.
- stSoftwareAU/VibeCoder#6003: Verify and apply default-branch-only deployment
  Environments after #5860 (read during this run; currently closed).
- `.github/workflows/release.yml` supplies the trigger, authentication,
  permissions, release recovery and failure-routing evidence. This is a workflow
  change with no UI surface.

```mermaid
flowchart TD
    A[Manifest push to Develop] --> B[release job: production Environment]
    B --> C{GitHub release exists?}
    C -- yes --> D[No-op]
    C -- no --> E[Create release: create or reuse tag]
    C -- failure --> F[notify depends on release]
    E -- failure --> F
```

## Test Plan

- [x] Add the binding, validator and release documentation.
- [x] Demonstrate the missing binding against the unchanged base workflow:
  `rebase/tests/version_release_workflows.rs::release_job_binds_to_the_production_environment`
  failed with `release job must bind to the production Environment`; the other
  12 tests passed. After the binding, the direct `rustc --test` run passed all
  13 tests. `cargo test --test version_release_workflows < /dev/null` also
  passed all 13 tests; the full Cargo gate passed this suite too.
- [x] Add `production_binding_accepts_literal_and_named_environment_forms`,
  `production_binding_rejects_missing_wrong_and_misplaced_environments` and
  `production_binding_refuses_an_unreadable_job_mapping` in
  `rebase/tests/version_release_workflows.rs`. Cases cover quotes, comments,
  indentation, multiline named bindings, missing/wrong names, a binding only on
  another job, step/run look-alikes and unsupported input, alongside allowed
  controls.
- [x] Retain the existing assertions in `release_cuts_tags_on_pushes_to_develop`
  and `release_fires_only_on_a_manifest_change`; add `main` as another excluded
  branch and `release_publication_is_not_triggered_by_tags`. No existing
  assertion or expected behaviour was removed.
- [x] Run the workflow corpus at base and head: the suite reads the two policed
  workflows, `release.yml` and `version-increment.yml`. Base correctly rejects
  the missing release binding; head passes. False positives: 0; false negatives:
  0. Fixture variants run in the same suite; Markdown archives are outside this
  validator's scope.
- [x] `cargo fmt --all -- --check`, `./scripts/actionlint.sh`, Markdown lint and
  `./quality.sh < /dev/null` passed. The full gate passed shell checks,
  dependency audit, Clippy, tests and documentation generation.

## Merge verification

PR CI and routine code review remain pending.

Required local checks skipped: none. Live Environment enforcement and release
publication were not exercised; post-deployment observations remain outside this
issue's acceptance scope, as specified in stSoftwareAU/VibeCoder#6003.
