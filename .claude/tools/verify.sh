#!/bin/zsh
# Usage: [WRITE=1] [PRE="<cmd>"] verify.sh <path>...
# Runs the full gate on an export of HEAD with the named working-tree paths laid over it, in the copy `verify` beside this script.
# PRE runs in the copy after its base commit, then `cargo xtask write` when WRITE=1, so the copy's `git status` lists what they and the gate changed.
set -e
R=/Users/bardiasamiee/Developer/zirbana; V=${ZIRBANA_SCRATCH:?set ZIRBANA_SCRATCH to the scratchpad folder of the session}/verify
mkdir -p $V
# Drop every file of the last run that is tracked or untracked and not ignored, keeping target, node_modules, and other ignored caches.
(cd $V && [ -d .git ] && { git ls-files -z | xargs -0 rm -f; git clean -fdq; }; rm -rf $V/.git) 2>/dev/null || true
git -C $R archive HEAD | tar -x -C $V
for p in "$@"; do mkdir -p $V/${p:h}; rsync -a --delete $R/$p ${V}/${p:h}/; done
cd $V && git init -q . && git add -A >/dev/null 2>&1 && git -c user.email=v@v -c user.name=v commit -qm base
mise trust -q . 2>/dev/null || true
if [ -n "$PRE" ]; then eval "$PRE"; fi
if [ -n "$WRITE" ]; then cargo xtask write > write.log 2>&1 || { tail -20 write.log; echo "gate exit=write-failed"; exit 1; }; fi
set +e
INSTA_UPDATE=always mise run gate > gate.log 2>&1; code=$?
rg -n '^\[gate\]|^error|^warning: unused|FAIL|Summary|panicked' gate.log | tail -30
echo "gate exit=$code"; git status --short | head -40
