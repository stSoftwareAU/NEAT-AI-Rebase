#!/usr/bin/env bash
# Hermetic tests for the copied scripts/runlib.sh (Issues #108, #107, #152).
#
# `scripts/runlib.sh` is NEAT-AI-core's canonical copy and is never edited here,
# so these tests assert the contract this repository depends on: the crate's
# install names (`neat_ai_rebase` beside the stamp `.neat-ai-rebase.version`),
# the already-installed skip that runs no cargo command at all, and a failed
# run that leaves the installed artefacts untouched.
#
# Issue #152 coverage: owned Cargo output goes to a locked
# `.rust-build-targets/run-*` scratch directory that is reclaimed after success
# or failure; abandoned runs are swept (even on the already-installed fast
# path); active (locked) and unrecognised runs are skipped; explicit or shared
# targets and unmarked legacy `target/` content are preserved. Every run uses a
# fixture repository and clears CARGO_TARGET_DIR, CARGO_BUILD_TARGET_DIR and
# NEAT_CARGO_CLEANUP_ROOT so the host environment cannot leak in.
#
# Never runs a real cargo build. Shims answer for `rustc` and log every `cargo`
# invocation, so "ran no cargo command" is asserted rather than assumed.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
RUNLIB="${SCRIPT_DIR}/runlib.sh"
WORK_DIR="$(mktemp -d)"
trap 'rm -rf "${WORK_DIR}"' EXIT
REAL_PATH="${PATH}"

# The names the canonical runlib.sh derives from the crate: the bin target
# carries `-` -> `_`, the stamp keeps the crate name as written.
CRATE="neat-ai-rebase"
BIN_NAME="neat_ai_rebase"

PASSED=0
FAILED=0

if [[ ! -x "${RUNLIB}" ]]; then
  echo "FAIL: runlib not found or not executable: ${RUNLIB}" >&2
  exit 2
fi

assert_eq() {
  local desc="$1" expected="$2" actual="$3"
  if [[ "${expected}" == "${actual}" ]]; then
    echo "  PASS: ${desc}"
    PASSED=$((PASSED + 1))
  else
    echo "  FAIL: ${desc}"
    echo "    expected: '${expected}'"
    echo "    actual:   '${actual}'"
    FAILED=$((FAILED + 1))
  fi
}

# `cargo` logs every invocation, answers the metadata queries the install path
# makes, and refuses `build` — so a run that reaches the compiler is proved by
# the log rather than assumed. `rustc` answers a version and a host target, so
# the toolchain gate neither downloads rustup nor reaches for a real compiler.
install_shims() {
  local bin_dir="$1" log="$2" manifest="$3"
  mkdir -p "${bin_dir}"
  cat >"${bin_dir}/cargo" <<EOF
#!/usr/bin/env bash
printf 'cargo %s\n' "\$*" >>"${log}"
case "\${1:-}" in
  metadata)
    # The workspace member, for the shape and version checks. The graph query
    # (--filter-platform) answers no packages, so the toolchain gate asks for
    # nothing.
    if [[ "\$*" == *--no-deps* ]]; then
      printf '%s\n' '{"packages":[{"name":"${CRATE}","version":"${VERSION}","manifest_path":"${manifest}","targets":[{"kind":["bin"],"name":"${BIN_NAME}"}]}],"target_directory":"'"\${SHIM_TARGET_DIR:-${WORK_DIR}/target}"'"}'
    else
      printf '%s\n' '{"packages":[]}'
    fi
    exit 0
    ;;
esac
if [[ "\${1:-}" == "build" ]]; then
  printf '%s\n' "\${CARGO_TARGET_DIR:-}" >"${log}.target"
  if [[ -n "\${CARGO_TARGET_DIR:-}" ]]; then
    mkdir -p "\${CARGO_TARGET_DIR}/release"
    printf 'partial output\n' >"\${CARGO_TARGET_DIR}/release/partial"
  fi
fi
echo "UNEXPECTED cargo: \$*" >&2
exit 99
EOF
  cat >"${bin_dir}/rustc" <<'EOF'
#!/usr/bin/env bash
if [[ "${1:-}" == "-vV" ]]; then
  echo "rustc 1.99.0 (0000000 2026-01-01)"
  echo "host: x86_64-unknown-linux-gnu"
  exit 0
fi
echo "rustc 1.99.0 (0000000 2026-01-01)"
EOF
  chmod +x "${bin_dir}/cargo" "${bin_dir}/rustc"
}

CARGO_HOME="${WORK_DIR}/cargo-home"
export CARGO_HOME
BIN_DIR="${CARGO_HOME}/bin"
STAMP="${BIN_DIR}/.${CRATE}.version"
CARGO_LOG="${WORK_DIR}/cargo.log"
mkdir -p "${BIN_DIR}"

# The version the manifest declares — the same value the fleet's stamp carries.
VERSION="$("${SCRIPT_DIR}/auto-version.sh" --print "${REPO_ROOT}/rebase/Cargo.toml")"

# The cleanup helper canonicalises the repo with `pwd -P`; so must the tests.
WORK_REAL="$(cd "${WORK_DIR}" && pwd -P)"
CLEANUP="${SCRIPT_DIR}/cargo-build-cleanup.sh"

# A fresh fixture repository: runlib only reads the manifests and toolchain pin.
make_fixture() {
  local fix="$1"
  mkdir -p "${fix}/rebase"
  cp "${REPO_ROOT}/Cargo.toml" "${fix}/Cargo.toml"
  cp "${REPO_ROOT}/rebase/Cargo.toml" "${fix}/rebase/Cargo.toml"
  cp "${REPO_ROOT}/rust-toolchain.toml" "${fix}/rust-toolchain.toml"
}

FIX="${WORK_DIR}/repo"
make_fixture "${FIX}"

install_shims "${WORK_DIR}/shim" "${CARGO_LOG}" "${FIX}/rebase/Cargo.toml"

# Run runlib in fixture $1 with the host's Cargo target variables cleared; any
# further arguments are extra `env` assignments. Sets OUT and RC.
run_runlib() {
  local fix="$1" errfile="$2"
  shift 2
  OUT="$(cd "${fix}" && env -u CARGO_TARGET_DIR -u CARGO_BUILD_TARGET_DIR -u NEAT_CARGO_CLEANUP_ROOT \
    "$@" PATH="${WORK_DIR}/shim:${REAL_PATH}" bash "${RUNLIB}" 2>"${errfile}")" && RC=0 || RC=$?
}

# Run the cleanup wrapper for fixture $1; remaining arguments are `-- COMMAND`.
run_wrapper() {
  local fix="$1" errfile="$2"
  shift 2
  OUT="$(env -u CARGO_TARGET_DIR -u CARGO_BUILD_TARGET_DIR -u NEAT_CARGO_CLEANUP_ROOT \
    PATH="${WORK_DIR}/shim:${REAL_PATH}" SHIM_TARGET_DIR="${fix}/target" \
    bash "${CLEANUP}" "${fix}" "$@" 2>"${errfile}")" && RC=0 || RC=$?
}

has() { grep -qF -- "$2" "$1" && echo 0 || echo 1; }
exists() { [[ -e "$1" ]] && echo yes || echo no; }

make_owned_run() {
  local run="$1"
  mkdir -p "${run}/target/release"
  printf 'neat-ai-cargo-build-v1\n' >"${run}/owner"
  : >"${run}/lock"
  printf 'blob\n' >"${run}/target/release/blob"
}

echo "=== already installed: no cargo command, bin path on stdout ==="
printf 'fake\n' >"${BIN_DIR}/${BIN_NAME}"
chmod +x "${BIN_DIR}/${BIN_NAME}"
printf '%s\n' "${VERSION}" >"${STAMP}"
: >"${CARGO_LOG}"

run_runlib "${FIX}" "${WORK_DIR}/already.err"
assert_eq "already-installed exits 0" "0" "${RC}"
assert_eq "already-installed stdout is the CLI path" \
  "${BIN_DIR}/${BIN_NAME}" "${OUT}"
assert_eq "already-installed names the crate and version on stderr" "0" \
  "$(grep -q "\[${CRATE}\] already installed v${VERSION}" "${WORK_DIR}/already.err" && echo 0 || echo 1)"
assert_eq "already-installed ran no cargo command" "" "$(cat "${CARGO_LOG}")"

echo ""
echo "=== stale stamp: a build is attempted and the install is left untouched ==="
printf '0.0.0-stale\n' >"${STAMP}"
: >"${CARGO_LOG}"

run_runlib "${FIX}" "${WORK_DIR}/rebuild.err"
assert_eq "stale stamp fails loud rather than reporting an install" "1" \
  "$([[ "${RC}" -ne 0 ]] && echo 1 || echo 0)"
assert_eq "stale stamp is not reported as already installed" "1" \
  "$(grep -q "already installed" "${WORK_DIR}/rebuild.err" && echo 0 || echo 1)"
assert_eq "stale stamp runs cargo build for the crate's own bin" "0" \
  "$(grep -q "^cargo build --release --package ${CRATE} --bin ${BIN_NAME}\$" "${CARGO_LOG}" && echo 0 || echo 1)"
assert_eq "the failed run left the stamp alone" "0.0.0-stale" "$(cat "${STAMP}")"
assert_eq "the failed run left the installed binary alone" "fake" \
  "$(cat "${BIN_DIR}/${BIN_NAME}")"
assert_eq "shim target outside the repo is preserved" "0" \
  "$(has "${WORK_DIR}/rebuild.err" "preserving operator/shared target ${WORK_DIR}/target")"

echo ""
echo "=== (a) already installed: sweeps an abandoned owned run ==="
printf '%s\n' "${VERSION}" >"${STAMP}"
: >"${CARGO_LOG}"
A="${WORK_DIR}/fix-a"
make_fixture "${A}"
A_REAL="${WORK_REAL}/fix-a"
make_owned_run "${A}/.rust-build-targets/run-abandoned"
run_runlib "${A}" "${WORK_DIR}/a.err"
assert_eq "sweep: already-installed exits 0" "0" "${RC}"
assert_eq "sweep: stdout is the CLI path" "${BIN_DIR}/${BIN_NAME}" "${OUT}"
assert_eq "sweep: ran no cargo command" "" "$(cat "${CARGO_LOG}")"
assert_eq "sweep: abandoned run removed" "no" "$(exists "${A}/.rust-build-targets/run-abandoned")"
assert_eq "sweep: stderr reports reclamation" "0" \
  "$(has "${WORK_DIR}/a.err" "Rust cleanup: reclaimed")"
assert_eq "sweep: stderr names the run path" "0" \
  "$(has "${WORK_DIR}/a.err" "${A_REAL}/.rust-build-targets/run-abandoned")"

echo ""
echo "=== (b) stale stamp, owned target: scratch reclaimed, legacy target kept ==="
printf '0.0.0-stale\n' >"${STAMP}"
: >"${CARGO_LOG}"
B="${WORK_DIR}/fix-b"
make_fixture "${B}"
B_REAL="${WORK_REAL}/fix-b"
mkdir -p "${B}/target"
printf 'legacy\n' >"${B}/target/legacy-keep"
rm -f "${CARGO_LOG}.target"
run_runlib "${B}" "${WORK_DIR}/b.err" SHIM_TARGET_DIR="${B_REAL}/target"
assert_eq "owned: failing build exits non-zero" "1" "$([[ "${RC}" -ne 0 ]] && echo 1 || echo 0)"
RECORDED="$(cat "${CARGO_LOG}.target")"
case "${RECORDED}" in
  "${B_REAL}/.rust-build-targets/run-"*/target) OWNED=yes ;;
  *) OWNED=no ;;
esac
assert_eq "owned: cargo was routed into a run-*/target scratch dir" "yes" "${OWNED}"
assert_eq "owned: run directory gone after the run" "no" "$(exists "$(dirname "${RECORDED}")")"
assert_eq "owned: stderr reports reclamation" "0" "$(has "${WORK_DIR}/b.err" "reclaimed")"
assert_eq "owned: legacy target content preserved" "yes" "$(exists "${B}/target/legacy-keep")"
assert_eq "owned: stamp untouched" "0.0.0-stale" "$(cat "${STAMP}")"
assert_eq "owned: installed binary untouched" "fake" "$(cat "${BIN_DIR}/${BIN_NAME}")"

echo ""
echo "=== (c) stale stamp, caller-supplied shared target is preserved ==="
: >"${CARGO_LOG}"
C="${WORK_DIR}/fix-c"
make_fixture "${C}"
mkdir -p "${WORK_DIR}/shared"
printf 'shared\n' >"${WORK_DIR}/shared/keep"
rm -f "${CARGO_LOG}.target"
run_runlib "${C}" "${WORK_DIR}/c.err" CARGO_TARGET_DIR="${WORK_DIR}/shared"
assert_eq "shared: failing build exits non-zero" "1" "$([[ "${RC}" -ne 0 ]] && echo 1 || echo 0)"
assert_eq "shared: cargo used the caller's target" "${WORK_DIR}/shared" "$(cat "${CARGO_LOG}.target")"
assert_eq "shared: its file survives" "yes" "$(exists "${WORK_DIR}/shared/keep")"
assert_eq "shared: stderr says preserving" "0" \
  "$(has "${WORK_DIR}/c.err" "preserving operator/shared target ${WORK_DIR}/shared")"
assert_eq "shared: no scratch run created" "no" "$(exists "${C}/.rust-build-targets")"

echo ""
echo "=== (d) wrapper, success: scratch reclaimed ==="
D="${WORK_DIR}/fix-d"
make_fixture "${D}"
D_REAL="${WORK_REAL}/fix-d"
# shellcheck disable=SC2016 # the command string expands in the child shell
run_wrapper "${D_REAL}" "${WORK_DIR}/d.err" -- bash -c \
  'mkdir -p "$CARGO_TARGET_DIR/release" && echo out >"$CARGO_TARGET_DIR/release/x" && printf "%s\n" "$CARGO_TARGET_DIR" >"$0"' \
  "${WORK_DIR}/d.target"
assert_eq "wrapper success: exits 0" "0" "${RC}"
RECORDED="$(cat "${WORK_DIR}/d.target")"
case "${RECORDED}" in
  "${D_REAL}/.rust-build-targets/run-"*/target) OWNED=yes ;;
  *) OWNED=no ;;
esac
assert_eq "wrapper success: target under run-*" "yes" "${OWNED}"
assert_eq "wrapper success: scratch gone" "no" "$(exists "$(dirname "${RECORDED}")")"
assert_eq "wrapper success: stderr reports reclamation" "0" "$(has "${WORK_DIR}/d.err" "reclaimed")"

echo ""
echo "=== (e) wrapper, failure: status propagates and scratch reclaimed ==="
E="${WORK_DIR}/fix-e"
make_fixture "${E}"
E_REAL="${WORK_REAL}/fix-e"
# shellcheck disable=SC2016 # the command string expands in the child shell
run_wrapper "${E_REAL}" "${WORK_DIR}/e.err" -- bash -c \
  'mkdir -p "$CARGO_TARGET_DIR" && echo out >"$CARGO_TARGET_DIR/x" && printf "%s\n" "$CARGO_TARGET_DIR" >"$0"; exit 7' \
  "${WORK_DIR}/e.target"
assert_eq "wrapper failure: exit status propagates" "7" "${RC}"
RECORDED="$(cat "${WORK_DIR}/e.target")"
assert_eq "wrapper failure: scratch gone" "no" "$(exists "$(dirname "${RECORDED}")")"
assert_eq "wrapper failure: stderr reports reclamation" "0" "$(has "${WORK_DIR}/e.err" "reclaimed")"

echo ""
echo "=== (f) active output is protected until its lock is released ==="
F="${WORK_DIR}/fix-f"
make_fixture "${F}"
F_REAL="${WORK_REAL}/fix-f"
RUN_ACTIVE="${F_REAL}/.rust-build-targets/run-active"
make_owned_run "${RUN_ACTIVE}"
# shellcheck source=scripts/cargo-build-cleanup.sh
source "${CLEANUP}"
exec 7>"${RUN_ACTIVE}/lock"
_cargo_cleanup_lock 7
run_wrapper "${F_REAL}" "${WORK_DIR}/f1.err" -- true
exec 7>&-
assert_eq "active: wrapper exits 0" "0" "${RC}"
assert_eq "active: locked run survives" "yes" "$(exists "${RUN_ACTIVE}/target/release/blob")"
assert_eq "active: stderr says skipped active" "0" \
  "$(has "${WORK_DIR}/f1.err" "skipped active build/test output")"
run_wrapper "${F_REAL}" "${WORK_DIR}/f2.err" -- true
assert_eq "released: wrapper exits 0" "0" "${RC}"
assert_eq "released: run reclaimed" "no" "$(exists "${RUN_ACTIVE}")"

echo ""
echo "=== (g) unmarked run directory is never removed ==="
G="${WORK_DIR}/fix-g"
make_fixture "${G}"
G_REAL="${WORK_REAL}/fix-g"
mkdir -p "${G_REAL}/.rust-build-targets/run-unmarked"
: >"${G_REAL}/.rust-build-targets/run-unmarked/lock"
printf 'mine\n' >"${G_REAL}/.rust-build-targets/run-unmarked/file"
run_wrapper "${G_REAL}" "${WORK_DIR}/g.err" -- true
assert_eq "unmarked: wrapper exits 0" "0" "${RC}"
assert_eq "unmarked: directory survives" "yes" "$(exists "${G_REAL}/.rust-build-targets/run-unmarked/file")"
assert_eq "unmarked: stderr says skipped unrecognised" "0" \
  "$(has "${WORK_DIR}/g.err" "skipped unrecognised")"

echo ""
echo "=== (h) usage error ==="
run_wrapper "${FIX}" "${WORK_DIR}/h.err" true
assert_eq "usage: missing -- exits 2" "2" "${RC}"

echo ""
echo "=== summary: ${PASSED} passed, ${FAILED} failed ==="
[[ "${FAILED}" -eq 0 ]]
