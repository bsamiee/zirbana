#!/bin/bash
# usage: sol.sh <copy> <report-n> <target text>
cd /Users/bardiasamiee/Developer/zirbana
S=${ZIRBANA_SCRATCH:?set ZIRBANA_SCRATCH to the scratchpad folder of the session}
timeout 90m codex exec --cd $S/sol/$1 --skip-git-repo-check -m gpt-6.2-sol -c model_reasoning_effort='"xhigh"' -c service_tier='"default"' -o $S/sol/report-$2.md "$(cat .claude/briefs/attack.md) $3" </dev/null > $S/sol/run-$2.log 2>&1
echo "exit $?"; wc -c $S/sol/report-$2.md
