#!/usr/bin/env bash
# cut-release-branch.sh — create the frozen release/<major>.<minor> branch
# from the commit that will become the next RC or final candidate.
#
# The release branch is cut once from the prepared candidate commit on main
# (VERSION already set to X.Y.Z). After that, product development continues
# on main; only blocker-class fixes are backported to the release branch and
# RCs/stable tags are cut from it. See docs/release/PIPELINE.md.
#
# Usage:
#   ./scripts/release/cut-release-branch.sh [options]
#
# Options:
#   --from <ref>       Commit/tag to cut from. Default: HEAD.
#   --branch <name>    Release branch name. Default: derived from VERSION at
#                      --from as release/<major>.<minor>. Must match when set.
#   --repo <path>      Repository to modify. Default: this checkout.
#   --remote <name>    Remote used by --push. Default: origin.
#   --push             Push the branch to --remote after creating it.
#   --dry-run          Report the branch and cut point without creating/pushing.
#   -h, --help         Show this help.
#
# Exit codes:
#   0  branch created (or already existed at the same commit)
#   1  repository/configuration error
#   2  usage error
#
# See docs/release/release-process.md ("Frozen release branches").

set -euo pipefail

# Ignore ambient repository redirection and replace refs: --repo is the only
# repository selector, and the cut must use the real objects.
unset GIT_DIR GIT_WORK_TREE
export GIT_NO_REPLACE_OBJECTS=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" && pwd)"
PROJECT_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
BRANCH_HELPER="${SCRIPT_DIR}/check-release-branch.sh"

FROM="HEAD"
BRANCH=""
REPO_ROOT="$PROJECT_ROOT"
REMOTE="origin"
PUSH=0
DRY_RUN=0

usage() {
    awk '
        NR == 1 { next }
        /^# cut-release-branch\.sh/ { started = 1 }
        started && /^#/ { sub(/^# ?/, ""); print; next }
        started { exit }
    ' "${BASH_SOURCE[0]:-$0}"
}

die_usage() {
    printf 'cut-release-branch: %s\n' "$*" >&2
    exit 2
}

die_repo() {
    printf 'cut-release-branch: %s\n' "$*" >&2
    exit 1
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --from)
            [ "$#" -ge 2 ] || die_usage "--from needs a value"
            FROM="$2"
            shift 2
            ;;
        --branch)
            [ "$#" -ge 2 ] || die_usage "--branch needs a value"
            BRANCH="$2"
            shift 2
            ;;
        --repo)
            [ "$#" -ge 2 ] || die_usage "--repo needs a value"
            REPO_ROOT="$2"
            shift 2
            ;;
        --remote)
            [ "$#" -ge 2 ] || die_usage "--remote needs a value"
            REMOTE="$2"
            shift 2
            ;;
        --push)
            PUSH=1
            shift
            ;;
        --dry-run)
            DRY_RUN=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            die_usage "unknown argument: $1 (try --help)"
            ;;
    esac
done

git -C "$REPO_ROOT" rev-parse --git-dir >/dev/null 2>&1 \
    || die_repo "not a git checkout: ${REPO_ROOT}"

FROM_SHA="$(git -C "$REPO_ROOT" rev-parse --verify --quiet "${FROM}^{commit}")" \
    || die_repo "cannot resolve --from revision: ${FROM}"
FROM_SHORT="$(git -C "$REPO_ROOT" rev-parse --short "${FROM_SHA}")"

VERSION_AT_FROM="$(git -C "$REPO_ROOT" show "${FROM_SHA}:VERSION" 2>/dev/null)" \
    || die_repo "cannot read VERSION at ${FROM} (${FROM_SHORT})"

EXPECTED_BRANCH="$("$BRANCH_HELPER" name "$VERSION_AT_FROM")" \
    || die_repo "VERSION at ${FROM} (${FROM_SHORT}) is not a valid release version: ${VERSION_AT_FROM}"

if [ -z "$BRANCH" ]; then
    BRANCH="$EXPECTED_BRANCH"
elif [ "$BRANCH" != "$EXPECTED_BRANCH" ]; then
    die_usage "--branch '$BRANCH' does not match VERSION ${VERSION_AT_FROM} at ${FROM} (expected '$EXPECTED_BRANCH')"
fi

case "$BRANCH" in
    release/*) ;;
    *) die_usage "refusing release branch '${BRANCH}': expected release/<major>.<minor>" ;;
esac

LOCAL_SHA="$(git -C "$REPO_ROOT" rev-parse --verify --quiet "refs/heads/${BRANCH}^{commit}" || true)"

# Inspect the remote branch itself (not only a local remote-tracking ref) so a
# clone without a local branch cannot create a diverged local branch or
# fast-forward an existing remote release branch to --from.
REMOTE_SHA=""
if git -C "$REPO_ROOT" remote get-url "$REMOTE" >/dev/null 2>&1; then
    set +e
    REMOTE_OUT="$(git -C "$REPO_ROOT" ls-remote --exit-code --heads "$REMOTE" \
        "refs/heads/${BRANCH}" 2>&1)"
    REMOTE_RC=$?
    set -e
    case "$REMOTE_RC" in
        0)
            REMOTE_SHA="$(printf '%s\n' "$REMOTE_OUT" | awk -v want="refs/heads/${BRANCH}" \
                '$2 == want { print $1; exit }')"
            if [ -z "$REMOTE_SHA" ]; then
                die_repo "remote '${REMOTE}' reported success but no refs/heads/${BRANCH}: ${REMOTE_OUT}"
            fi
            ;;
        2)
            # ls-remote --exit-code returns 2 when no matching ref exists.
            REMOTE_SHA=""
            ;;
        *)
            die_repo "cannot inspect remote '${REMOTE}' for branch '${BRANCH}' (git ls-remote exit ${REMOTE_RC}): ${REMOTE_OUT}"
            ;;
    esac
elif [ "$PUSH" -eq 1 ]; then
    die_repo "remote '${REMOTE}' is not configured in ${REPO_ROOT}; cannot --push"
fi

if [ -n "$LOCAL_SHA" ] && [ -n "$REMOTE_SHA" ] && [ "$LOCAL_SHA" != "$REMOTE_SHA" ]; then
    LOCAL_SHORT="$(git -C "$REPO_ROOT" rev-parse --short "${LOCAL_SHA}")"
    REMOTE_SHORT="$(git -C "$REPO_ROOT" rev-parse --short "${REMOTE_SHA}")"
    die_repo "local branch '${BRANCH}' is at ${LOCAL_SHORT} but remote '${REMOTE}/${BRANCH}' is at ${REMOTE_SHORT}; refusing to move or reconcile either. Cut a new versioned release line instead."
fi

EXISTING_SHA="${LOCAL_SHA:-$REMOTE_SHA}"
if [ -n "$EXISTING_SHA" ]; then
    EXISTING_SHORT="$(git -C "$REPO_ROOT" rev-parse --short "${EXISTING_SHA}")"
    if [ "$EXISTING_SHA" != "$FROM_SHA" ]; then
        if [ -n "$LOCAL_SHA" ]; then
            die_repo "branch '${BRANCH}' already exists at ${EXISTING_SHORT}; refusing to move it to ${FROM_SHORT} (${FROM}). Cut a new versioned release line instead."
        fi
        die_repo "remote branch '${REMOTE}/${BRANCH}' already exists at ${EXISTING_SHORT}; refusing to move it to ${FROM_SHORT} (${FROM}) or create a diverged local branch. Cut a new versioned release line instead."
    fi
    if [ "$DRY_RUN" -eq 1 ]; then
        if [ -n "$LOCAL_SHA" ]; then
            printf 'cut-release-branch: would reuse %s at %s (%s)\n' "$BRANCH" "$FROM_SHORT" "$FROM"
        else
            printf 'cut-release-branch: would create local %s at %s (%s) matching existing remote %s/%s\n' \
                "$BRANCH" "$FROM_SHORT" "$FROM" "$REMOTE" "$BRANCH"
        fi
    elif [ -n "$LOCAL_SHA" ]; then
        printf 'cut-release-branch: %s already exists at %s (%s)\n' "$BRANCH" "$FROM_SHORT" "$FROM"
    else
        git -C "$REPO_ROOT" branch "$BRANCH" "$FROM_SHA"
        printf 'cut-release-branch: created local %s at %s (%s) matching existing remote %s/%s\n' \
            "$BRANCH" "$FROM_SHORT" "$FROM" "$REMOTE" "$BRANCH"
    fi
else
    if [ "$DRY_RUN" -eq 1 ]; then
        printf 'cut-release-branch: would create %s at %s (%s) for VERSION %s\n' \
            "$BRANCH" "$FROM_SHORT" "$FROM" "$VERSION_AT_FROM"
    else
        git -C "$REPO_ROOT" branch "$BRANCH" "$FROM_SHA"
        printf 'cut-release-branch: created %s at %s (%s) for VERSION %s\n' \
            "$BRANCH" "$FROM_SHORT" "$FROM" "$VERSION_AT_FROM"
    fi
fi

if [ "$PUSH" -eq 1 ]; then
    if [ "$DRY_RUN" -eq 1 ]; then
        printf 'cut-release-branch: would push %s to %s\n' "$BRANCH" "$REMOTE"
    else
        # Pin the push lease to the remote state checked above (absent or the
        # same commit). It is not a force-move: if the remote changed in the
        # meantime the push is rejected instead of moving the branch.
        git -C "$REPO_ROOT" push --set-upstream \
            "--force-with-lease=refs/heads/${BRANCH}:${REMOTE_SHA}" \
            "$REMOTE" "refs/heads/${BRANCH}:refs/heads/${BRANCH}"
        printf 'cut-release-branch: pushed %s to %s\n' "$BRANCH" "$REMOTE"
    fi
fi
