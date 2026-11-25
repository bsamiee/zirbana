#!/bin/bash
# usage: sol.sh <name> <brief> <arguments-file> [copy]
# One run of `codex` on GPT: the shared file and the brief, unchanged, then the arguments, with BASE and SCRATCH filled here. Read-only in
# the project by default; `copy` gives it a private export of HEAD with a build folder cloned from a warm one's registry crates, for a
# brief that changes code to see a test fail, and removes that build folder when the run ends. Its report is <scratch>/agents/<name>/report.md.
set -euo pipefail
R=$(git -C "$(dirname "$0")" rev-parse --show-toplevel); cd "$R" || exit 1
S=${ZIRBANA_SCRATCH:?set ZIRBANA_SCRATCH to the scratchpad folder of the session}
name=$1; brief=$2; arguments=$3; mode=${4:-read}
D=$S/agents/$name; mkdir -p "$D"
where=(--cd "$R" --sandbox read-only)
if [ "$mode" = copy ]; then
  rm -rf "$D/copy"; mkdir -p "$D/copy"; git archive HEAD | tar -x -C "$D/copy"
  warm=$S/verify/target; [ -d "$warm" ] || warm=$R/target
  # As in check.sh: the workspace's own crates go from the clone, and a temporary file a running build removes fails the copy of it alone.
  cd "$D/copy"; mise trust -q . 2> /dev/null
  if [ -d "$warm" ]; then cp -c -R "$warm" target || true; cargo clean -q --workspace; fi
  cd "$R"
  where=(--cd "$D/copy" --skip-git-repo-check)
fi
prompt="$(cat .claude/briefs/common.md)

$(cat ".claude/briefs/$brief.md")
NAME: $name
BASE: $(git rev-parse --short HEAD)
SCRATCH: $S
$(cat "$arguments")

Your report is your final message, whole."
rc=0; timeout 90m codex exec --ephemeral --strict-config "${where[@]}" -m gpt-6.2-sol -c model_reasoning_effort='"xhigh"' -c service_tier='"default"' -o "$D/report.md" "$prompt" </dev/null > "$D/run.log" 2>&1 || rc=$?
echo "exit $rc"; rm -rf "$D/copy/target"; wc -c "$D/report.md"
