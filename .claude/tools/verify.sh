#!/bin/bash
# usage: [WRITE=1] [PRE="<cmd>"] verify.sh <path>...
# Runs the full gate on an export of HEAD with the named paths of the checkout laid over it, in the folder `verify` of the scratch folder,
# so the gate sees committed code and this change and nothing an agent has half written. PRE runs in the copy first, then `cargo xtask
# write` when WRITE=1, then the metrics test writes its snapshot, which a change of the census takes in the commit that causes it, and the
# gate then fails any other snapshot that differs. Exits with the gate's status. `land.sh` then commits exactly the tree this checked.
set -uo pipefail
R=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
S=${ZIRBANA_SCRATCH:?set ZIRBANA_SCRATCH to the scratchpad folder of the session}; V=$S/verify
mkdir -p "$V"
# Every file of the last run goes but the ignored caches (target, node_modules): untracked files first, while the copy's ignore file still
# stands, then tracked ones. HEAD is then laid as one commit and the named paths as another.
(cd "$V" && [ -d .git ] && { git clean -fdq; git ls-files -z | xargs -0 rm -f; }; rm -rf "$V/.git") 2>/dev/null || true
# A folder the last run's patch added is left empty by the removal above, and a test that walks folders reads it as a case with no files.
(cd "$V" && find . -mindepth 1 -type d -empty -not -path './target/*' -not -path '*/node_modules/*' -not -path '*/.venv/*' -delete) 2>/dev/null || true
git -C "$R" rev-parse HEAD > "$S/verify.base"
git -C "$R" archive HEAD | tar -x -C "$V"
cd "$V" && git init -q . && git add -A > /dev/null 2>&1 && git -c user.email=v@v -c user.name=v commit -qm base && git branch base
for p in "${@%/}"; do # A trailing slash would make rsync lay the folder's contents over its parent, deleting its siblings there
  if [ -e "$R/$p" ] || [ -L "$R/$p" ]; then mkdir -p "$V/$(dirname "$p")"; rsync -a --delete "$R/$p" "$V/$(dirname "$p")/"; else rm -rf "${V:?}/$p"; fi
done
git add -A > /dev/null 2>&1; git -c user.email=v@v -c user.name=v commit -qm laid --allow-empty
mise trust -q . 2> /dev/null || true
if [ -n "${PRE:-}" ]; then eval "$PRE"; fi
if [ -n "${WRITE:-}" ]; then cargo xtask write > write.log 2>&1 || { tail -20 write.log; echo "gate exit=write-failed"; exit 1; }; fi
INSTA_UPDATE=always mise exec -- cargo nextest run -p zirbana-tests -E 'test(metrics_match_their_snapshot)' > metrics.log 2>&1 || { tail -20 metrics.log; echo "gate exit=metrics-failed"; exit 1; }
mise run gate > gate.log 2>&1; code=$?
rg -n '^\[gate\]|^error|^warning: unused|FAIL|Summary|panicked' gate.log | tail -30
echo "gate exit=$code"; git status --short | head -40
exit "$code"
