#!/bin/bash
# usage: agy.sh <name> <brief> <arguments-file>
# One read-only run of `agy` on Gemini: the shared file and the brief, unchanged, then the arguments, with BASE and SCRATCH filled here.
# Its report is <scratch>/agents/<name>/report.md.
set -euo pipefail
R=$(git -C "$(dirname "$0")" rev-parse --show-toplevel); cd "$R"
S=${ZIRBANA_SCRATCH:?set ZIRBANA_SCRATCH to the scratchpad folder of the session}
name=$1; brief=$2; arguments=$3
D=$S/agents/$name; mkdir -p "$D"
prompt="$(cat .claude/briefs/common.md)

$(cat ".claude/briefs/$brief.md")
NAME: $name
BASE: $(git rev-parse --short HEAD)
SCRATCH: $S
$(cat "$arguments")

Your report is your final message, whole."
agy -p "$prompt" --disable-slash-commands --add-dir "$D" --model gemini-4-neon --effort xhigh --settings '{"permissions":{"deny":["write_file(*)"]}}' --output-format json --print-timeout 60m > "$D/run.json" 2> "$D/run.err" || rc=$?
echo "agy exit=${rc:-0}"; jq -r '"status \(.status) \(.finished_reason // "")"' "$D/run.json"
jq -er '.response // empty' "$D/run.json" > "$D/report.md"; wc -c "$D/report.md"
