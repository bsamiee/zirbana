#!/bin/bash
# usage: agy.sh <n> <brief> <files...>
set -e
cd /Users/bardiasamiee/Developer/zirbana
S=${ZIRBANA_SCRATCH:?set ZIRBANA_SCRATCH to the scratchpad folder of the session}
n=$1; brief=$2; shift 2
sha=$(git rev-parse --short HEAD)
agy -p "$(cat .claude/briefs/$brief.md) the files below as commit $sha holds them, each read with \`git show $sha:<path>\`, since other agents hold uncommitted edits in this checkout: $*" --disable-slash-commands --model gemini-4-neon --effort xhigh --settings '{"permissions":{"deny":["write_file(*)"]}}' --output-format json --print-timeout 60m > $S/agy/review-$n.json 2> $S/agy/review-$n.err
jq -r .response $S/agy/review-$n.json > $S/agy/review-$n.md
wc -c $S/agy/review-$n.md
