#!/usr/bin/env bash
#
# sync-upstream.sh - list upstream Hasura v3 commits that are not yet in MokeQL.
#
# MokeQL's history is `git subtree split --prefix=v3` of hasura/graphql-engine.
# This script:
#   1. fetches upstream into a cached bare clone
#      (default ~/.cache/mokeql/upstream.git, override with MOKEQL_UPSTREAM_CACHE),
#   2. re-runs `git subtree split --prefix=v3` there, storing the result in the
#      cache as branch `mokeql-v3-split`,
#   3. copies this repo's `main` into the cache under a temporary ref and lists
#      split commits whose patch is not in main (`git cherry`). Commits whose
#      subject already appears in main are flagged, because after MokeQL
#      changes files (e.g. rebranding) patch-ids stop matching and the subject
#      is the remaining clue.
#
# It never modifies `main`, your working tree or any ref in this repository,
# and it removes its temporary ref when done. The split takes a few minutes on
# first run.
#
# Usage:
#   scripts/sync-upstream.sh [--since DATE] [--branch UPSTREAM_BRANCH] [--base REF]
#
#   --since DATE     only list upstream commits committed after DATE (e.g. 2026-12-01)
#   --branch NAME    upstream branch to split (default: master)
#   --base REF       local ref to compare against (default: main)
#
# Output lines:  <sha> <date> <subject>   [already in main by subject?]
# To cherry-pick the listed commits:
#   git fetch ~/.cache/mokeql/upstream.git mokeql-v3-split
#   git switch -c sync/upstream-$(date +%F) main
#   git cherry-pick -x <sha>...

set -euo pipefail

UPSTREAM_URL="${MOKEQL_UPSTREAM_URL:-https://github.com/hasura/graphql-engine.git}"
CACHE="${MOKEQL_UPSTREAM_CACHE:-$HOME/.cache/mokeql/upstream.git}"
BRANCH="master"
BASE="main"
SINCE=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --since) SINCE="${2:?--since needs a date}"; shift 2 ;;
    --branch) BRANCH="${2:?--branch needs a name}"; shift 2 ;;
    --base) BASE="${2:?--base needs a ref}"; shift 2 ;;
    -h|--help) sed -n '2,/^$/p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

REPO="$(git rev-parse --show-toplevel)"
BASE_SHA="$(git -C "$REPO" rev-parse --verify "$BASE^{commit}")"
TMP_REF="refs/mokeql-sync/base-$$"
SPLIT_BRANCH="mokeql-v3-split"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/mokeql-sync.XXXXXX")"

cleanup() {
  git -C "$CACHE" update-ref -d "$TMP_REF" 2>/dev/null || true
  rm -rf "$WORK"
}
trap cleanup EXIT

if [[ ! -d "$CACHE" ]]; then
  echo "Cloning $UPSTREAM_URL into $CACHE (first run, this takes a while)..." >&2
  mkdir -p "$(dirname "$CACHE")"
  git clone --bare --single-branch --branch "$BRANCH" "$UPSTREAM_URL" "$CACHE" >&2
else
  echo "Fetching $BRANCH from $UPSTREAM_URL..." >&2
  git -C "$CACHE" fetch --quiet "$UPSTREAM_URL" "+refs/heads/$BRANCH:refs/heads/$BRANCH"
fi

echo "Splitting v3/ from upstream $BRANCH..." >&2
# git subtree needs a work tree; use a throwaway one that shares the cache's objects.
git -C "$CACHE" worktree prune
git -C "$CACHE" worktree add --quiet --no-checkout --detach "$WORK/wt" "refs/heads/$BRANCH" >&2
SPLIT_SHA="$(git -C "$WORK/wt" subtree split --prefix=v3 "refs/heads/$BRANCH" 2>/dev/null)"
git -C "$CACHE" worktree remove --force "$WORK/wt"
git -C "$CACHE" update-ref "refs/heads/$SPLIT_BRANCH" "$SPLIT_SHA"

# Bring local main into the cache under a temporary ref so both histories are comparable.
git -C "$CACHE" fetch --quiet "$REPO" "+$BASE_SHA:$TMP_REF"

SUBJECTS="$WORK/main-subjects"
MERGE_BASE="$(git -C "$CACHE" merge-base "$TMP_REF" "$SPLIT_SHA" || true)"
if [[ -n "$MERGE_BASE" ]]; then
  git -C "$CACHE" log --format=%s "$MERGE_BASE..$TMP_REF" > "$SUBJECTS"
else
  git -C "$CACHE" log --format=%s "$TMP_REF" > "$SUBJECTS"
fi

RECENT="$WORK/recent"
if [[ -n "$SINCE" ]]; then
  git -C "$CACHE" rev-list --since="$SINCE" "$SPLIT_SHA" "^$TMP_REF" > "$RECENT"
fi

count=0
while read -r mark sha; do
  [[ "$mark" == "+" ]] || continue
  if [[ -n "$SINCE" ]] && ! grep -qxF -- "$sha" "$RECENT"; then
    continue
  fi
  line="$(git -C "$CACHE" log -1 --format='%h %cs %s' "$sha")"
  subject="$(git -C "$CACHE" log -1 --format=%s "$sha")"
  if grep -qxF -- "$subject" "$SUBJECTS"; then
    line="$line   [subject already in $BASE]"
  fi
  echo "$line"
  count=$((count + 1))
done < <(git -C "$CACHE" cherry "$TMP_REF" "$SPLIT_SHA")

echo >&2
echo "$count upstream v3 commit(s) not in $BASE by patch-id (split head: $SPLIT_SHA)." >&2
echo "Split branch cached as '$SPLIT_BRANCH' in $CACHE." >&2
