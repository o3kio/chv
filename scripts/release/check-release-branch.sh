#!/usr/bin/env bash
# check-release-branch.sh — derive a release branch name and verify that a
# revision belongs to the frozen release line.
#
# RCs and stable tags are cut from a frozen branch named
# `release/<major>.<minor>` (for v0.4.0: `release/0.4`), never from `main`.
# Product work (cluster-1.0 / E-epic) continues on `main` without moving the
# release branch or invalidating an open Stage C qualification window.
#
# Usage:
#   ./scripts/release/check-release-branch.sh name <version-or-tag>
#   ./scripts/release/check-release-branch.sh check --version <version-or-tag> \
#       [--head <rev>] [--branch <name>] [--repo <path>] [--remote <name>]
#
# Commands:
#   name     Print release/<major>.<minor> derived from a version or tag.
#            Accepts vX.Y.Z, vX.Y.Z-rc.N, X.Y.Z and X.Y.Z-rc.N.
#   check    Verify --head is contained in the release branch derived from
#            --version (or the branch named by --branch, which must match).
#            Local branches and remote-tracking refs (origin/<branch>) are
#            both accepted. When --remote is passed explicitly, the
#            remote-tracking ref is preferred over a local branch so callers
#            check the current remote release branch; otherwise the local
#            branch is preferred for local use, with remote-tracking fallback.
#
# Exit codes:
#   0  success / revision is on the release branch
#   1  revision is not contained in the release branch
#   2  usage or repository error (including a missing release branch)
#
# See docs/release/PIPELINE.md and docs/release/release-process.md.

set -euo pipefail

# Ignore ambient repository redirection and replace refs: --repo is the only
# repository selector, and the check must see the real objects.
unset GIT_DIR GIT_WORK_TREE
export GIT_NO_REPLACE_OBJECTS=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" && pwd)"
PROJECT_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"

die() {
    printf 'check-release-branch: %s\n' "$*" >&2
    exit 2
}

usage() {
    awk '
        NR == 1 { next }
        /^# check-release-branch\.sh/ { started = 1 }
        started && /^#/ { sub(/^# ?/, ""); print; next }
        started { exit }
    ' "${BASH_SOURCE[0]:-$0}"
}

release_branch_name() {
    local raw="$1"
    raw="${raw#refs/tags/}"
    raw="${raw#v}"
    # Accept MAJOR.MINOR.PATCH with an optional -rc.N suffix (the only
    # release tag forms). The full anchor rejects 0.4foo and partial versions.
    if [[ ! "$raw" =~ ^([0-9]+)\.([0-9]+)\.[0-9]+(-rc\.[0-9]+)?$ ]]; then
        printf 'check-release-branch: cannot derive release branch from version %q (expected X.Y.Z or vX.Y.Z-rc.N)\n' "$1" >&2
        return 2
    fi
    printf 'release/%s.%s\n' "${BASH_REMATCH[1]}" "${BASH_REMATCH[2]}"
}

cmd="${1:-}"
if [ "$#" -gt 0 ]; then
    shift
fi

case "$cmd" in
    name)
        [ "$#" -eq 1 ] || die "name needs exactly one version or tag"
        release_branch_name "$1" || exit 2
        ;;
    check)
        VERSION_ARG=""
        HEAD_REF="HEAD"
        BRANCH=""
        REPO_ROOT="$PROJECT_ROOT"
        REMOTE="origin"
        REMOTE_EXPLICIT=0
        while [ "$#" -gt 0 ]; do
            case "$1" in
                --version)
                    [ "$#" -ge 2 ] || die "--version needs a value"
                    VERSION_ARG="$2"
                    shift 2
                    ;;
                --head)
                    [ "$#" -ge 2 ] || die "--head needs a value"
                    HEAD_REF="$2"
                    shift 2
                    ;;
                --branch)
                    [ "$#" -ge 2 ] || die "--branch needs a value"
                    BRANCH="$2"
                    shift 2
                    ;;
                --repo)
                    [ "$#" -ge 2 ] || die "--repo needs a value"
                    REPO_ROOT="$2"
                    shift 2
                    ;;
                --remote)
                    [ "$#" -ge 2 ] || die "--remote needs a value"
                    REMOTE="$2"
                    REMOTE_EXPLICIT=1
                    shift 2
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

        [ -n "$VERSION_ARG" ] || die "check requires --version"
        EXPECTED="$(release_branch_name "$VERSION_ARG")" || exit 2
        if [ -z "$BRANCH" ]; then
            BRANCH="$EXPECTED"
        elif [ "$BRANCH" != "$EXPECTED" ]; then
            die "release branch '$BRANCH' does not match version '$VERSION_ARG' (expected '$EXPECTED')"
        fi

        git -C "$REPO_ROOT" rev-parse --git-dir >/dev/null 2>&1 \
            || die "not a git checkout: ${REPO_ROOT}"

        HEAD_SHA="$(git -C "$REPO_ROOT" rev-parse --verify --quiet "${HEAD_REF}^{commit}")" \
            || die "cannot resolve revision: ${HEAD_REF}"
        HEAD_SHORT="$(git -C "$REPO_ROOT" rev-parse --short "${HEAD_SHA}")"

        BRANCH_SHA=""
        BRANCH_REF=""
        if [ "$REMOTE_EXPLICIT" -eq 1 ]; then
            CANDIDATE_REFS=(
                "refs/remotes/${REMOTE}/${BRANCH}"
                "refs/heads/${BRANCH}"
            )
        else
            CANDIDATE_REFS=(
                "refs/heads/${BRANCH}"
                "refs/remotes/${REMOTE}/${BRANCH}"
            )
        fi
        for candidate in "${CANDIDATE_REFS[@]}"; do
            if candidate_sha="$(git -C "$REPO_ROOT" rev-parse --verify --quiet "${candidate}^{commit}")"; then
                BRANCH_SHA="$candidate_sha"
                BRANCH_REF="$candidate"
                break
            fi
        done
        if [ -z "$BRANCH_SHA" ]; then
            cat >&2 <<EOF
check-release-branch: release branch '${BRANCH}' not found in ${REPO_ROOT}.
  Expected local refs/heads/${BRANCH} or refs/remotes/${REMOTE}/${BRANCH}.
  Cut the frozen line from the next RC/final candidate first:
    ./scripts/release/cut-release-branch.sh --from <ref> --push
  RCs and stable tags are cut only from the release branch, not from main.
EOF
            exit 2
        fi
        BRANCH_SHORT="$(git -C "$REPO_ROOT" rev-parse --short "${BRANCH_SHA}")"

        if ! git -C "$REPO_ROOT" merge-base --is-ancestor "$HEAD_SHA" "$BRANCH_SHA"; then
            cat >&2 <<EOF
check-release-branch: revision ${HEAD_REF} (${HEAD_SHORT}) is not contained in release branch ${BRANCH} (${BRANCH_REF} at ${BRANCH_SHORT}).
  RCs and stable tags must be cut from the frozen release branch; main
  continues product development and is not a release source. Move the change
  off main (backport only blocker-class fixes) or cut the release branch at
  the intended candidate commit.
EOF
            exit 1
        fi

        printf 'OK: %s (%s) is contained in release branch %s (%s at %s).\n' \
            "$HEAD_REF" "$HEAD_SHORT" "$BRANCH" "$BRANCH_REF" "$BRANCH_SHORT"
        ;;
    -h|--help)
        usage
        ;;
    "")
        usage >&2
        exit 2
        ;;
    *)
        die "unknown command: ${cmd} (try --help)"
        ;;
esac
