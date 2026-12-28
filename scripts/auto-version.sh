#!/usr/bin/env bash
# auto-version.sh — keep the crate version moving so unattended machines rebuild.
#
# COPY CONTRACT (Issue #1001): this file has one home — `scripts/auto-version.sh`
# on NEAT-AI-core `Develop`. Every NEAT-AI family repository that bumps its crate
# version copies it byte-for-byte into its own `scripts/auto-version.sh`;
# behaviour changes are made *here* and re-copied outward, never edited
# downstream. It is generic over the crate: the package name and version are
# read from the manifest given, so one copy serves every crate. See README.md →
# "Canonical family scripts (Issue #1001)"; gate: `tests/scripts/auto_version.bats`.
#
# The unattended machines key their rebuild off the crate version: a binary is
# rebuilt only when the version recorded beside it differs from the version in
# the manifest (the contract NEAT-AI-core's `scripts/runlib.sh` uses). A PR
# that changes code without changing the version therefore ships nothing — the
# machines keep running the stale binary. CI runs this script on every PR so the
# bump happens whether or not the author remembered it.
#
# Usage:
#   auto-version.sh --print <manifest>
#       Print the [package] version declared in <manifest>.
#
#   auto-version.sh <manifest> <base-version> [lockfile]
#       Compare <manifest>'s version with the base branch's <base-version>:
#         head < base  → fail loud; a downgrade reuses a version the machines
#                        have already built, so the new binary never installs
#         head > base  → leave it alone; this PR has already bumped it
#         head == base → bump the patch in <manifest>, and in <lockfile> when
#                        one is given
#       The effective version is printed to stdout either way.
#
#   auto-version.sh --base-ref <ref> [--check] [--lockfile <file>] [--] <manifest> <path>...
#       Changed-paths mode: compare <manifest>'s version with the one committed
#       at git <ref>, and bump the patch (in <manifest>, and in <file> when
#       --lockfile is given) only when something under <path>... (git
#       pathspecs, passed verbatim) changed in `git diff <ref>...HEAD`. It
#       exists so NEAT-AI-Backpropagation and NEAT-AI-Lamarck can drop their
#       own `bump-*-version.sh` (their path list is passed as <path>...).
#       Options must come before <manifest>; --base-ref, --check or --lockfile
#       after it is a usage error unless an explicit -- precedes <manifest>.
#       With --check and --lockfile the lockfile rewrite is dry-run too, so --check
#       also refuses a lockfile the real run would refuse.
#       The decision is on versions and paths only. Exit status:
#         0  bumped (with --check: would bump; nothing is written)
#         1  no bump needed (already ahead of <ref>, or no changes under <path>...)
#         2  usage, parse or git error, or a version downgrade
#       The effective (new, or unchanged) version is printed to stdout.

set -euo pipefail

# Exit status of die: 1 for the original modes, 2 in the changed-paths mode.
DIE_STATUS=1

die() {
  echo "auto-version.sh: $1" >&2
  exit "$DIE_STATUS"
}

# Echo the first `<key> = "<value>"` read from stdin (the one manifest parser).
parse_field() {
  awk -v key="$1" '
    $0 ~ "^" key " = \"" { sub("^" key " = \"", ""); sub("\"$", ""); print; exit }
  '
}

# Echo the first `<key> = "<value>"` of the manifest's leading [package] table.
manifest_field() {
  local file="$1" key="$2" value
  [ -f "$file" ] || die "no such manifest: $file"
  value="$(parse_field "$key" <"$file")"
  [ -n "$value" ] || die "no [package] $key in $file"
  printf '%s\n' "$value"
}

require_semver() {
  printf '%s' "$1" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' \
    || die "malformed version (expected x.y.z): $1"
}

# Echo 1, 0 or -1 for $1 greater than, equal to, or less than $2.
version_cmp() {
  local a_major a_minor a_patch b_major b_minor b_patch
  IFS='.' read -r a_major a_minor a_patch <<<"$1"
  IFS='.' read -r b_major b_minor b_patch <<<"$2"
  local -a a=("$a_major" "$a_minor" "$a_patch")
  local -a b=("$b_major" "$b_minor" "$b_patch")
  local i
  for i in 0 1 2; do
    if [ "${a[$i]}" -gt "${b[$i]}" ]; then
      echo 1
      return
    fi
    if [ "${a[$i]}" -lt "${b[$i]}" ]; then
      echo -1
      return
    fi
  done
  echo 0
}

# Write a Cargo.lock with the version of a single [[package]] entry rewritten to
# the file $4. Never touches $1; the caller moves $4 into place.
rewrite_lockfile() {
  local lock="$1" pkg="$2" new="$3" out="$4"
  [ -f "$lock" ] || die "no such lockfile: $lock"
  awk -v pkg="$pkg" -v new="$new" '
    /^\[\[package\]\]/ { in_pkg = 0 }
    $0 == "name = \"" pkg "\"" { in_pkg = 1 }
    in_pkg && /^version = / { $0 = "version = \"" new "\""; in_pkg = 0; hits++ }
    { print }
    END { if (hits != 1) exit 1 }
  ' "$lock" >"$out" || die "expected exactly one [[package]] entry for '$pkg' in $lock"
}

# apply_bump <manifest> <package> <current> <new> [lockfile]
# Produce every rewritten file first and only then move them into place, so a
# lockfile that cannot be rewritten leaves the manifest at its old version
# (otherwise a re-run would report "already ahead" and keep the stale lock).
apply_bump() {
  local manifest="$1" package="$2" current="$3" new="$4" lockfile="${5:-}"
  tmp="$(mktemp)" || die "could not create a temporary file"
  lock_tmp=""
  awk -v old="$current" -v new="$new" '
    !done && $0 == "version = \"" old "\"" { $0 = "version = \"" new "\""; done = 1 }
    { print }
    END { if (!done) exit 1 }
  ' "$manifest" >"$tmp" || die "could not rewrite the [package] version in $manifest"

  if [ -n "$lockfile" ]; then
    lock_tmp="$(mktemp)" || die "could not create a temporary file"
    rewrite_lockfile "$lockfile" "$package" "$new" "$lock_tmp"
  fi

  mv "$tmp" "$manifest" || die "could not write $manifest"
  if [ -n "$lockfile" ]; then
    mv "$lock_tmp" "$lockfile" || die "could not write $lockfile"
  fi
  echo "auto-version.sh: bumped $package $current -> $new" >&2
}

tmp=""
lock_tmp=""
git_err=""
trap 'rm -f "$tmp" "$lock_tmp" "$git_err"' EXIT

if [ "${1:-}" = "--print" ]; then
  [ "$#" -eq 2 ] || die "usage: auto-version.sh --print <manifest>"
  version="$(manifest_field "$2" version)"
  require_semver "$version"
  printf '%s\n' "$version"
  exit 0
fi

case "${1:-}" in
  --base-ref | --check | --lockfile)
    DIE_STATUS=2
    usage="usage: auto-version.sh --base-ref <ref> [--check] [--lockfile <file>] [--] <manifest> <path>..."
    base_ref=""
    check=0
    lockfile=""
    after_dashdash=0
    while [ "$#" -gt 0 ]; do
      case "$1" in
        --base-ref)
          [ "$#" -ge 2 ] || die "$usage"
          base_ref="$2"
          shift 2
          ;;
        --lockfile)
          [ "$#" -ge 2 ] || die "$usage"
          lockfile="$2"
          shift 2
          ;;
        --check)
          check=1
          shift
          ;;
        --)
          shift
          after_dashdash=1
          break
          ;;
        -*)
          die "unknown option: $1 ($usage)"
          ;;
        *)
          break
          ;;
      esac
    done
    [ -n "$base_ref" ] || die "--base-ref is required ($usage)"
    [ "$#" -ge 2 ] || die "$usage"
    manifest="$1"
    shift
    if [ "$after_dashdash" -eq 0 ]; then
      for arg in "$@"; do
        case "$arg" in
          --base-ref | --check | --lockfile)
            die "option $arg after the manifest ($usage)"
            ;;
        esac
      done
    fi

    [ -f "$manifest" ] || die "no such manifest: $manifest"
    current="$(manifest_field "$manifest" version)"
    package="$(manifest_field "$manifest" name)"
    require_semver "$current"

    git rev-parse --verify --quiet "${base_ref}^{commit}" >/dev/null 2>&1 \
      || die "base ref not found: $base_ref"

    rel_path="$(git ls-files --full-name --error-unmatch -- "$manifest" 2>/dev/null)" \
      || die "manifest is not tracked by git: $manifest"
    base="$(git show "${base_ref}:${rel_path}" 2>/dev/null | parse_field version)" || base=""
    [ -n "$base" ] \
      || die "cannot read the base version from ${base_ref}:${rel_path} — refusing to guess whether this branch is already bumped"
    require_semver "$base"

    case "$(version_cmp "$current" "$base")" in
      -1)
        die "version downgraded: $base -> $current ($manifest must never go backwards vs the base branch — the machines rebuild off this version)"
        ;;
      1)
        echo "auto-version.sh: already ahead of the base branch ($base -> $current) — no bump needed" >&2
        printf '%s\n' "$current"
        exit 1
        ;;
    esac

    git_err="$(mktemp)" || die "could not create a temporary file"
    if ! changed="$(git diff --name-only "${base_ref}...HEAD" -- "$@" 2>"$git_err")"; then
      die "git diff ${base_ref}...HEAD failed: $(head -n 1 "$git_err")"
    fi
    if [ -z "$changed" ]; then
      echo "auto-version.sh: no changes under $* vs $base_ref — no bump needed" >&2
      printf '%s\n' "$current"
      exit 1
    fi
    echo "auto-version.sh: changed under $* vs $base_ref:" >&2
    printf '%s\n' "$changed" | sed 's/^/  /' >&2 || die "could not list the changed files"

    IFS='.' read -r major minor patch <<<"$current"
    new="$major.$minor.$((patch + 1))"
    if [ "$check" -eq 1 ]; then
      if [ -n "$lockfile" ]; then
        # Dry run of the lockfile rewrite, so --check refuses a lockfile the real run would refuse.
        lock_tmp="$(mktemp)" || die "could not create a temporary file"
        rewrite_lockfile "$lockfile" "$package" "$new" "$lock_tmp"
      fi
      echo "auto-version.sh: would bump $package $current -> $new" >&2
      printf '%s\n' "$new"
      exit 0
    fi
    apply_bump "$manifest" "$package" "$current" "$new" "$lockfile"
    printf '%s\n' "$new"
    exit 0
    ;;
esac

[ "$#" -eq 2 ] || [ "$#" -eq 3 ] \
  || die "usage: auto-version.sh <manifest> <base-version> [lockfile]"

manifest="$1"
base="${2#v}"
lockfile="${3:-}"

current="$(manifest_field "$manifest" version)"
package="$(manifest_field "$manifest" name)"
require_semver "$base"
require_semver "$current"

case "$(version_cmp "$current" "$base")" in
  -1)
    die "version downgraded: $base -> $current ($manifest must never go backwards vs the base branch — the machines rebuild off this version)"
    ;;
  1)
    echo "auto-version.sh: already ahead of the base branch ($base -> $current) — no bump needed" >&2
    printf '%s\n' "$current"
    exit 0
    ;;
esac

IFS='.' read -r major minor patch <<<"$current"
new="$major.$minor.$((patch + 1))"

apply_bump "$manifest" "$package" "$current" "$new" "$lockfile"
printf '%s\n' "$new"
