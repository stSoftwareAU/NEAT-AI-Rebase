#!/usr/bin/env bash
# Black-box entry point coverage; no Rust compiler or network is used.
set -euo pipefail
# Fixtures own their target selection independently of an enclosing quality gate.
unset CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR NEAT_CARGO_CLEANUP_ROOT
repo=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
entries=(quality.sh)
for entry in "${entries[@]}"; do
  for scenario in success failure shared; do
    case_root="$work/$(echo "$entry" | tr / _)-$scenario"
    mkdir -p "$case_root/repo/scripts" "$case_root/bin" "$case_root/home" "$case_root/repo/$(dirname "$entry")"
    cp "$repo/$entry" "$case_root/repo/$entry"
    if [[ -f "$repo/scripts/cargo-build-cleanup.sh" ]]; then
      cp "$repo/scripts/cargo-build-cleanup.sh" "$case_root/repo/scripts/"
    fi
    for script in test-runlib test-build-cleanup test_ledger_study_evidence.py actionlint test-auto-version test-changelog-release test-sbom-diff; do
      printf '#!/usr/bin/env bash\nexit 0\n' > "$case_root/repo/scripts/$script"
      chmod +x "$case_root/repo/scripts/$script"
      cp "$case_root/repo/scripts/$script" "$case_root/repo/scripts/$script.sh"
    done
    for tool in shellcheck cargo-deny actionlint markdownlint-cli2 deno python3; do
      printf '#!/usr/bin/env bash\nexit 0\n' > "$case_root/bin/$tool"
      chmod +x "$case_root/bin/$tool"
    done
    cat > "$case_root/bin/cargo" <<'CARGO'
#!/usr/bin/env bash
set -eu
if [[ "$1" = metadata ]]; then
  printf '{"target_directory":"%s/target"}\n' "$FIXTURE/repo"
  exit 0
fi
case "$1" in
  build|clippy|test|doc|run)
    target="${CARGO_TARGET_DIR:-$FIXTURE/repo/target}"
    mkdir -p "$target/release"
    printf object > "$target/object"
    printf '#!/usr/bin/env bash\nexit 0\n' > "$target/release/neat_ai_refinery"
    chmod +x "$target/release/neat_ai_refinery"
    printf '%s\n' "$target" >> "$FIXTURE/targets"
    if [[ "$1" = run ]]; then
      test -x "${NEAT_AI_REFINERY_BINARY_PATH:-$FIXTURE/repo/target/release/neat_ai_refinery}"
    fi
    [[ "$SCENARIO" != failure ]] || exit 31
    ;;
esac
CARGO
    chmod +x "$case_root/bin/cargo"
    mkdir -p "$case_root/repo/target" "$case_root/shared"
    printf keep > "$case_root/repo/target/keep"
    printf keep > "$case_root/shared/keep"
    status=0
    (
      cd "$case_root/repo"
      export PATH="$case_root/bin:$PATH" HOME="$case_root/home" FIXTURE="$case_root" SCENARIO="$scenario"
      unset CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR
      if [[ "$scenario" = shared ]]; then export CARGO_TARGET_DIR="$case_root/shared"; fi
      bash "$entry"
    ) > "$case_root/log" 2>&1 || status=$?
    expected=0
    [[ "$scenario" != failure ]] || expected=31
    if [[ "$status" != "$expected" ]]; then cat "$case_root/log"; echo "FAIL $entry $scenario status $status != $expected"; exit 1; fi
    test -s "$case_root/targets"
    while IFS= read -r target; do
      if [[ "$scenario" = shared ]]; then
        test -f "$target/object"
      elif [[ -e "$target/object" ]]; then
        echo "FAIL $entry $scenario left owned output: $target"; exit 1
      fi
    done < "$case_root/targets"
    test "$(cat "$case_root/repo/target/keep")" = keep
    test "$(cat "$case_root/shared/keep")" = keep
    echo "PASS $entry $scenario"
  done
done
