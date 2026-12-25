#!/usr/bin/env bash
# Every commit in <range> carries a message .githooks/commit-msg accepts: one conventional line,
# no body and no trailers (so no `Co-Authored-By`, no tool attribution). The hook only guards
# clones that enabled it; release.sh and sync-github.sh run this before anything is published,
# because a published commit can only be corrected by rewriting history.
#   scripts/ci/check_commit_messages.sh origin/main..main
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
[ $# -eq 1 ] || { echo "usage: scripts/ci/check_commit_messages.sh <range>" >&2; exit 2; }
msg=$(mktemp); trap 'rm -f "$msg"' EXIT
bad=0
for c in $(git rev-list --reverse "$1"); do
  git log -1 --format=%B "$c" > "$msg"
  if ! sh .githooks/commit-msg "$msg"; then
    git log -1 --format='  in %h %s' "$c" >&2
    bad=1
  fi
done
[ "$bad" -eq 0 ] || { echo "error: reword these commits before publishing them" >&2; exit 1; }
