#!/bin/bash
# usage: land.sh <verify-out> <message-file> <generated files from the verify copy, comma-separated or -> <path>...
# Commits only when the verify output holds `gate exit=0`, and only the named paths and generated files:
# whatever another agent staged is unstaged first and left in the working tree. Every step stops the script on failure.
set -euo pipefail
cd /Users/bardiasamiee/Developer/zirbana
S=${ZIRBANA_SCRATCH:?set ZIRBANA_SCRATCH to the scratchpad folder of the session}
out=$1; msg=$2; gen=$3; shift 3
grep -q '^gate exit=0$' "$out" || { echo "REFUSED: $out holds no green gate"; tail -4 "$out"; exit 1; }
files=(); if [ "$gen" != "-" ]; then IFS=, read -ra files <<< "$gen"; fi
# A named path whose bytes are no longer the ones the gate read is refused: an agent wrote it after the gate began.
for p in "$@"; do
  if [ -e "$p" ] && ! diff -rq "$p" "$S/verify/$p" > /dev/null 2>&1; then echo "REFUSED: $p CHANGED SINCE GATE"; exit 1; fi
done
# A named path that left both the working tree and the index is a deletion already staged, which `git add` would refuse.
for p in "$@"; do
  if [ -e "$p" ] || [ -n "$(git ls-files -- "$p" | head -1)" ]; then git add -A -- "$p"; fi
done
# A generated file is staged from the verify copy and checked out. One written `=path` is staged from it and the working file is left,
# for a file another agent is editing whose gated form is the last commit plus a patch.
kept=()
for i in "${!files[@]}"; do
  f=${files[$i]}; hold=0
  if [ "${f#=}" != "$f" ]; then f=${f#=}; hold=1; files[$i]=$f; fi
  h=$(git hash-object -w "$S/verify/$f"); git update-index --add --cacheinfo 100644,"$h","$f"
  if [ $hold -eq 0 ]; then git checkout -q -- "$f"; fi
done
# Unstage every staged path that is neither named nor under a named path nor a generated file.
git diff --cached --name-only -z | while IFS= read -r -d '' staged; do
  keep=0
  for p in "$@" ${files[@]+"${files[@]}"}; do
    p=${p%/}
    if [ "$staged" = "$p" ] || [ "${staged#"$p"/}" != "$staged" ]; then keep=1; break; fi
  done
  if [ $keep -eq 0 ]; then echo "UNSTAGED (not named): $staged"; git reset -q -- "$staged"; fi
done
git diff --cached --stat | tail -1
git commit -q -F "$msg"
git log --oneline -1
