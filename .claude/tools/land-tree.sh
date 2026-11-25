#!/bin/bash
# usage: land-tree.sh <verify-out> <message-file>
# For a change made by one script on a clean checkout and by the same script in the verify copy: commits the whole working tree
# only when the gate is green and the checkout's tree equals the copy's, after taking the snapshot the gate wrote.
set -euo pipefail
cd /Users/bardiasamiee/Developer/zirbana
S=${ZIRBANA_SCRATCH:?set ZIRBANA_SCRATCH to the scratchpad folder of the session}
out=$1; msg=$2
grep -q '^gate exit=0$' "$out" || { echo "REFUSED: $out holds no green gate"; tail -4 "$out"; exit 1; }
rm -f $S/verify/gate.log $S/verify/write.log
for f in $(cd $S/verify && git status --porcelain -uall | cut -c4-); do [ -f "$S/verify/$f" ] && mkdir -p "$(dirname "$f")" && cp "$S/verify/$f" "$f"; done
git add -A
mine=$(git write-tree); theirs=$(cd $S/verify && git add -A && git write-tree)
[ "$mine" = "$theirs" ] || { echo "REFUSED: the checkout's tree $mine is not the gated tree $theirs"; git diff --cached --stat | tail -3; exit 1; }
git diff --cached --stat | tail -1
git commit -q -F "$msg"
git log --oneline -1
