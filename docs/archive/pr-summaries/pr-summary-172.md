# PR summary: Issue #172

## Summary

Before:
The `markdownlint` job in `markdown-lint.yml` set up Node with
`node-version: "lts/*"`, a floating selector. Run 50802763811 (2026-12-21) got
Node 26.15.0, which is below the patched floor 26.15.1.

After:
The setup-node step pins the exact release `26.15.1`, and the step after it
runs `test "$(node --version)" = "v26.15.1"`, so the job fails before anything
is installed if the runner serves another Node. The action SHA pins,
permissions, install pins, gates and check names are unchanged.

Node 26 up to 26.15.0 has a critical V8 `JSON.parse` vulnerability, fixed in
26.15.1, and the 9 December 2026 security releases set the patched floors
24.24.0 and 22.24.0.

Closes #172.
