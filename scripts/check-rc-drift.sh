#!/usr/bin/env bash
# Markdown backticks inside single-quoted printf format strings are literal,
# not command substitutions. The directive must precede the first command to
# apply to the whole file.
# shellcheck disable=SC2016
#
# check-rc-drift.sh — enforce the documented final-RC / stable-tag delta gate.
#
# The stable tag must contain the final release candidate's product code. Only
# documentation and the changelog may be added after that tag:
#
#   docs/**, CHANGELOG.md
#
# Any other path between the final RC and HEAD means stable would ship code
# that no release-candidate lane, post-publication lane, or field day has
# exercised. In that case, cut a new RC and re-qualify it; do not tag stable.
#
# See:
#   docs/plans/2026-11-05-v0.4.0-field-qualification.md  (Stage D / §7)
#   docs/release/release-process.md                      (Promote RC to stable)
#
# Usage:
#   ./scripts/check-rc-drift.sh [options]
#
# Options:
#   --base <tag>        Final-RC tag to compare against. Default: the highest
#                       vX.Y.Z-rc.N tag reachable from --head.
#   --base-prefix <p>   Select the highest RC tag matching "<p>-rc.*" instead
#                       (for example --base-prefix v0.4.0). Works in shallow
#                       clones once the tags are fetched.
#   --head <rev>        Revision to check. Default: HEAD.
#   --repo <path>       Repository to inspect. Default: this checkout.
#   --allow <regex>     Extra path regex to allow (repeatable). Use sparingly;
#                       the default allowlist is docs/ and CHANGELOG.md. The
#                       value must match a whole path; a leading ^ and a
#                       trailing unescaped $ are stripped, so use `ui/.*` for
#                       a directory and `ui/package.json` for one file.
#   --strict            Exit 1 when non-documentation paths differ.
#                       Without this flag the check reports and exits 0.
#   --require-base      Exit 2 when no release-candidate tag can be found.
#                       The release workflow sets this for stable tags: a
#                       stable release must be promoted from a qualified RC.
#   --release-branch <name>
#                       Require both --head and the RC base tag to be contained
#                       in the frozen release branch <name> (for example
#                       release/0.4 for v0.4.0). Resolves refs/heads/<name> or
#                       refs/remotes/<remote>/<name>.
#   --require-release-branch
#                       Derive release/<major>.<minor> from --base-prefix (or
#                       --base) and apply the same containment check. The
#                       release workflow and `make check-rc-drift` set this so
#                       RC/stable gating targets the release branch, not main.
#   -h, --help          Show this help.
#
# Exit codes:
#   0  clean, not applicable, or drift reported in non-strict mode
#   1  drift found in --strict mode
#   2  usage or repository error, or --require-base found no RC tag
#
# GitHub Actions writes a job summary when GITHUB_STEP_SUMMARY is set.

set -euo pipefail

# Ignore ambient repository redirection and replace refs: --repo is the only
# repository selector, and the check must see the real objects.
unset GIT_DIR GIT_WORK_TREE
export GIT_NO_REPLACE_OBJECTS=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" && pwd)"
PROJECT_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

BASE=""
BASE_PREFIX=""
HEAD_REF="HEAD"
REPO_ROOT="$PROJECT_ROOT"
STRICT=0
REQUIRE_BASE=0
RELEASE_BRANCH=""
REQUIRE_RELEASE_BRANCH=0
EXTRA_ALLOW=()

usage() {
    # Print the documented header block, starting at the script title so the
    # SC2016 directive above it never appears in --help.
    awk '
        NR == 1 { next }
        /^# check-rc-drift\.sh/ { started = 1 }
        started && /^#/ { sub(/^# ?/, ""); print; next }
        started { exit }
    ' "${BASH_SOURCE[0]:-$0}"
}

die() {
    printf 'check-rc-drift: %s\n' "$*" >&2
    exit 2
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --base)
            [ "$#" -ge 2 ] || die "--base needs a value"
            BASE="$2"
            shift 2
            ;;
        --base-prefix)
            [ "$#" -ge 2 ] || die "--base-prefix needs a value"
            BASE_PREFIX="$2"
            shift 2
            ;;
        --head)
            [ "$#" -ge 2 ] || die "--head needs a value"
            HEAD_REF="$2"
            shift 2
            ;;
        --repo)
            [ "$#" -ge 2 ] || die "--repo needs a value"
            REPO_ROOT="$2"
            shift 2
            ;;
        --allow)
            [ "$#" -ge 2 ] || die "--allow needs a value"
            # Not a widening guard (a value is wrapped as ^(...)$, so even an
            # empty one matches nothing); this catches `--allow "$VAR"` with
            # VAR unset early, with a clear message instead of a silent no-op.
            [ -n "$2" ] || die "--allow needs a non-empty regex"
            EXTRA_ALLOW+=("$2")
            shift 2
            ;;
        --strict)
            STRICT=1
            shift
            ;;
        --require-base)
            REQUIRE_BASE=1
            shift
            ;;
        --release-branch)
            [ "$#" -ge 2 ] || die "--release-branch needs a value"
            [ -n "$2" ] || die "--release-branch needs a non-empty branch name"
            RELEASE_BRANCH="$2"
            shift 2
            ;;
        --require-release-branch)
            REQUIRE_RELEASE_BRANCH=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            die "unknown argument: $1 (try --help)"
            ;;
    esac
done

if [ -n "$BASE" ] && [ -n "$BASE_PREFIX" ]; then
    die "--base and --base-prefix are mutually exclusive"
fi

git -C "$REPO_ROOT" rev-parse --git-dir >/dev/null 2>&1 \
    || die "not a git checkout: ${REPO_ROOT}"

git -C "$REPO_ROOT" rev-parse --verify --quiet "${HEAD_REF}^{commit}" >/dev/null \
    || die "cannot resolve --head revision: ${HEAD_REF}"

HEAD_SHA="$(git -C "$REPO_ROOT" rev-parse --short "${HEAD_REF}^{commit}")"

if [ -z "$BASE" ]; then
    if [ -n "$BASE_PREFIX" ]; then
        # Version sort, not commit topology: works in shallow checkouts once
        # the tag refs exist, and picks the highest rc.N rather than the
        # nearest tag.
        BASE="$(git -C "$REPO_ROOT" tag --list "${BASE_PREFIX}-rc.*" \
            --sort=-version:refname)"
        # First line only; `head -n 1` would SIGPIPE a very long tag list.
        BASE="${BASE%%$'\n'*}"
    else
        # --tags includes lightweight tags; --match narrows to RC tags.
        BASE="$(git -C "$REPO_ROOT" describe --tags --abbrev=0 \
            --match 'v[0-9]*.[0-9]*.[0-9]*-rc.*' "$HEAD_REF" 2>/dev/null || true)"
    fi
fi

if [ -z "$BASE" ]; then
    if [ "$REQUIRE_BASE" -eq 1 ]; then
        cat >&2 <<EOF
check-rc-drift: no release-candidate tag found for ${HEAD_REF}.

A stable release must be promoted from a qualified release candidate: the
stable tag may only add documentation and CHANGELOG.md on top of the final RC
so the tested artifacts and the published artifact share product code.

Cut and qualify an RC first, then promote it. Re-run this gate afterwards:
  ./scripts/check-rc-drift.sh --base-prefix ${BASE_PREFIX:-vX.Y.Z} --head ${HEAD_REF} --require-release-branch --strict
EOF
        exit 2
    fi
    cat <<EOF
check-rc-drift: no release-candidate tag found for ${HEAD_REF}; skipping.
  Expected before the first RC tag exists. The release workflow passes
  --base-prefix + --require-base for stable tags, where this check is mandatory.
EOF
    exit 0
fi

git -C "$REPO_ROOT" rev-parse --verify --quiet "${BASE}^{commit}" >/dev/null \
    || die "cannot resolve RC tag '${BASE}' (shallow clone? fetch tags with: git fetch --tags --force)"

BASE_SHA="$(git -C "$REPO_ROOT" rev-parse --short "${BASE}^{commit}")"

# A stable candidate must live on the frozen release branch, not main. The
# check covers both the candidate being tagged and the RC base it is promoted
# from, so a newer RC cut on main cannot become the comparison point.
if [ "$REQUIRE_RELEASE_BRANCH" -eq 1 ] && [ -z "$RELEASE_BRANCH" ]; then
    BRANCH_SOURCE="${BASE_PREFIX:-$BASE}"
    BRANCH_HELPER="${SCRIPT_DIR}/release/check-release-branch.sh"
    [ -x "$BRANCH_HELPER" ] || die "missing release-branch helper: ${BRANCH_HELPER}"
    RELEASE_BRANCH="$("$BRANCH_HELPER" name "$BRANCH_SOURCE")" || exit 2
fi
if [ -n "$RELEASE_BRANCH" ]; then
    BRANCH_SOURCE="${BASE_PREFIX:-$BASE}"
    BRANCH_HELPER="${SCRIPT_DIR}/release/check-release-branch.sh"
    [ -x "$BRANCH_HELPER" ] || die "missing release-branch helper: ${BRANCH_HELPER}"
    "$BRANCH_HELPER" check --version "$BRANCH_SOURCE" --head "$BASE" \
        --branch "$RELEASE_BRANCH" --repo "$REPO_ROOT" || exit $?
    "$BRANCH_HELPER" check --version "$BRANCH_SOURCE" --head "$HEAD_REF" \
        --branch "$RELEASE_BRANCH" --repo "$REPO_ROOT" || exit $?
fi

# Default allowlist: documentation and the changelog only. Anything else is
# product or release engineering that the final RC did not exercise.
ALLOW_RE='^(docs/|CHANGELOG\.md$)'
for extra in ${EXTRA_ALLOW[@]+"${EXTRA_ALLOW[@]}"}; do
    # Match the whole path. Appending the value as a bare alternative would
    # make `--allow docs` allowlist `crates/docs.rs` too, which is the same
    # silent widening an empty value would cause.
    extra="${extra#^}"
    stripped="${extra%$}"
    if [ "$stripped" != "$extra" ]; then
        # The value ended in an escaped dollar (a literal '$' in the path),
        # so that '$' is not an anchor and the backslash stays.
        case "$stripped" in
            *\\) ;;
            *) extra="$stripped" ;;
        esac
    fi
    ALLOW_RE="${ALLOW_RE}|^(${extra})$"
done

declare -a OFFENDERS=()
TOTAL=0
ALLOWED=0

# Capture first: inside a process substitution a failing `git diff` is invisible
# to `set -e`, and an empty result would be reported as a clean pass.
if ! DIFF_PATHS="$(git -C "$REPO_ROOT" -c core.quotePath=false \
    diff --name-only --no-renames "${BASE}..${HEAD_REF}")"; then
    die "git diff failed for ${BASE}..${HEAD_REF} (incomplete or corrupt clone?)"
fi

while IFS= read -r path; do
    [ -n "$path" ] || continue
    TOTAL=$((TOTAL + 1))
    if [[ "$path" =~ $ALLOW_RE ]]; then
        ALLOWED=$((ALLOWED + 1))
    else
        OFFENDERS+=("$path")
    fi
done <<<"$DIFF_PATHS"

DRIFT=${#OFFENDERS[@]}

print_summary() {
    printf 'RC drift check\n'
    printf '  base:  %s (%s)\n' "$BASE" "$BASE_SHA"
    printf '  head:  %s (%s)\n' "$HEAD_REF" "$HEAD_SHA"
    if [ -n "$RELEASE_BRANCH" ]; then
        printf '  release branch: %s\n' "$RELEASE_BRANCH"
    fi
    printf '  files: %d changed, %d allowlisted, %d non-documentation\n' \
        "$TOTAL" "$ALLOWED" "$DRIFT"
}

write_step_summary() {
    [ -n "${GITHUB_STEP_SUMMARY:-}" ] || return 0
    {
        printf '## RC drift check\n\n'
        printf '| Field | Value |\n|---|---|\n'
        printf '| Base RC | `%s` (`%s`) |\n' "$BASE" "$BASE_SHA"
        printf '| Head | `%s` (`%s`) |\n' "$HEAD_REF" "$HEAD_SHA"
        printf '| Non-documentation paths | %d |\n\n' "$DRIFT"
        if [ "$DRIFT" -gt 0 ]; then
            printf 'The final-RC delta gate allows only `docs/` and `CHANGELOG.md`.\n'
            printf 'Cut a new release candidate from this tree and re-qualify it,\n'
            printf 'or keep these changes off the frozen release branch.\n\n'
            printf '<details><summary>Offending paths</summary>\n\n'
            limit=50
            i=0
            for path in "${OFFENDERS[@]}"; do
                i=$((i + 1))
                [ "$i" -le "$limit" ] || break
                printf -- '- `%s`\n' "$path"
            done
            if [ "$DRIFT" -gt "$limit" ]; then
                printf -- '- … and %d more\n' "$((DRIFT - limit))"
            fi
            printf '\n</details>\n'
        else
            printf 'Clean: only allowlisted documentation paths differ from `%s`.\n' "$BASE"
        fi
    } >> "$GITHUB_STEP_SUMMARY"
}

print_summary
write_step_summary

if [ "$DRIFT" -eq 0 ]; then
    printf 'check-rc-drift: OK — HEAD is the final-RC product code plus documentation.\n'
    exit 0
fi

printf '\ncheck-rc-drift: %d non-documentation path(s) differ from %s:\n' \
    "$DRIFT" "$BASE" >&2
limit=50
i=0
for path in "${OFFENDERS[@]}"; do
    i=$((i + 1))
    [ "$i" -le "$limit" ] || break
    printf '  %s\n' "$path" >&2
done
if [ "$DRIFT" -gt "$limit" ]; then
    printf '  … and %d more\n' "$((DRIFT - limit))" >&2
fi

cat >&2 <<EOF

The documented stable gate allows only docs/ and CHANGELOG.md after the final
release candidate. HEAD contains product or release-engineering changes that
no rc lane, post-publication lane, or field day exercised.

Do one of:
  1. cut a new release candidate from this tree and re-run the qualification
     and field drills, or
  2. move these changes off the frozen release branch and tag stable from the
     final-RC product code plus documentation.

See docs/plans/2026-11-05-v0.4.0-field-qualification.md §7 and
docs/release/release-process.md ("Promote RC to stable").
EOF

if [ "$STRICT" -eq 1 ]; then
    exit 1
fi

printf '\ncheck-rc-drift: advisory mode — not failing (use --strict to enforce).\n' >&2
exit 0
