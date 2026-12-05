#!/usr/bin/env bash
# Local gate — mirrors `.github/workflows/ci.yml`.
#
# One documented command for a clean checkout:  ./quality.sh
set -euo pipefail

if [ -f "$HOME/.cargo/env" ]; then
  # shellcheck disable=SC1091
  source "$HOME/.cargo/env"
fi

QUALITY_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
if [[ "${NEAT_CARGO_CLEANUP_ROOT:-}" != "$QUALITY_ROOT" ]]; then
  # Owned Cargo output goes to a locked .rust-build-targets/run-* scratch directory
  # that is reclaimed after success, failure or interruption (Issue #152).
  exec bash "$QUALITY_ROOT/scripts/cargo-build-cleanup.sh" "$QUALITY_ROOT" -- bash "$QUALITY_ROOT/quality.sh" "$@"
fi

export RUSTFLAGS="-D warnings"
echo "Pre-deployment Quality Check (NEAT-AI-Rebase)"
echo "============================================="

echo "Checking bash script syntax..."
find . -name "*.sh" -type f -not -path "./target/*" -not -path "./.rust-build-targets/*" -not -path "./.git/*" -exec bash -n {} \;

echo "Running shellcheck on bash scripts..."
if ! command -v shellcheck &>/dev/null; then
  echo "shellcheck is required — install: https://github.com/koalaman/shellcheck#installing"
  exit 1
fi
SHELLCHECK_FAILED=0
while IFS= read -r script; do
  echo "  shellcheck: $script"
  if ! shellcheck -x -s bash "$script"; then
    SHELLCHECK_FAILED=1
  fi
done < <(find . -name "*.sh" -type f -not -path "./target/*" -not -path "./.rust-build-targets/*" -not -path "./.git/*")
if [[ "$SHELLCHECK_FAILED" -ne 0 ]]; then
  echo "shellcheck: FAILED"
  exit 1
fi
echo "shellcheck: all scripts passed"

echo "Checking scripts/runlib.sh already-installed contract and cleanup lifecycle (Issues #108, #107, #152)..."
./scripts/test-runlib.sh

echo "Running the #140 study receipt auditor tests (python3 standard library)..."
if ! command -v python3 &>/dev/null; then
  echo "python3 is required for scripts/test_ledger_study_evidence.py"
  exit 1
fi
python3 -B scripts/test_ledger_study_evidence.py < /dev/null

echo "Linting GitHub Actions workflows..."
./scripts/actionlint.sh

echo "Running licence and dependency audit (cargo-deny)..."
if ! command -v cargo-deny &>/dev/null; then
  echo "cargo-deny not installed — skipping (CI runs it for real)"
else
  cargo deny check
fi

echo "Checking formatting..."
cargo fmt --all -- --check

echo "Running linter..."
cargo clippy --workspace --all-targets --all-features -- \
  -D warnings \
  -D clippy::filter_next \
  -D clippy::collapsible_if

echo "Running tests..."
cargo test --workspace --all-features -q

echo "Building documentation..."
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features

echo "All quality checks passed!"
