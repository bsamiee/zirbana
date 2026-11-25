#!/bin/bash
# usage: land.sh <verify-out> <message-file>
# Commits exactly the tree the gate checked: the difference between the gate's copy and the commit it was exported from goes into the
# index, so HEAD is always a gated tree whatever anyone wrote in the checkout meanwhile, and nothing is refused for a file that changed
# since. Files the gate itself wrote (a snapshot, generated files) are then checked out, and every other working file stays as it is.
set -euo pipefail
R=$(git -C "$(dirname "$0")" rev-parse --show-toplevel); cd "$R"
S=${ZIRBANA_SCRATCH:?set ZIRBANA_SCRATCH to the scratchpad folder of the session}; V=$S/verify
grep -q '^gate exit=0$' "$1" || { echo "REFUSED: $1 holds no green gate"; tail -4 "$1"; exit 1; }
[ "$(cat "$S/verify.base")" = "$(git rev-parse HEAD)" ] || { echo "REFUSED: HEAD moved since the gate was exported, run it again"; exit 1; }
rm -f "$V/gate.log" "$V/write.log"
written=$(cd "$V" && git status --porcelain -uall | cut -c4-)
git reset -q
(cd "$V" && git add -A && git diff --cached --binary base) | git apply --cached --allow-empty -
git diff --cached --stat | tail -1
git commit -q -F "$2"
for f in $written; do git checkout -q -- "$f" 2> /dev/null || rm -f "$f"; done
git log --oneline -1
