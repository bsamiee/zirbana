#!/bin/bash
# usage: suite.sh <n> <files...>  — whole-suite test review at the pinned commit
set -e
cd /Users/bardiasamiee/Developer/zirbana
S=${ZIRBANA_SCRATCH:?set ZIRBANA_SCRATCH to the scratchpad folder of the session}
n=$1; shift
sha=$(git rev-parse --short HEAD)
extra="This run is one of three that together read the whole test suite of the repository, so read every file named, each whole. Beside what the brief asks, report three more things, each with path:line and the change as code complete enough to paste. First, junk to delete whole and rebuild: every test, helper, fixture, strategy, and table whose logic a rewrite from the specs would not keep, with the rebuilt test in full where a behavior of the specs still needs one, and no finding that only trims a junk test. Second, the runner: read .config/nextest.toml, Cargo.toml, and each test crate's Cargo.toml, then cargo-nextest's own documentation of its newest release for profiles, per-test overrides, test groups, default-filter, slow and leak timeouts, retries, archives, and its setup scripts, and rstest, proptest, and insta at their pinned releases under ~/.cargo/registry/src, and name each feature the suite restates by hand or lacks, with the config or attribute lines to write. Third, the Rust of the tests themselves against the coding rules the brief names: hand-written code a crate member provides, helpers with one reader, strings standing for a kind, a function past about 60 lines, and each type or alias no test needs. The files, as commit $sha holds them, each read with \`git show $sha:<path>\`, since other agents hold uncommitted edits in this checkout: $*"
agy -p "$(cat .claude/briefs/tests.md) $extra" --disable-slash-commands --model gemini-4-neon --effort xhigh --settings '{"permissions":{"deny":["write_file(*)"]}}' --output-format json --print-timeout 60m > $S/agy/review-$n.json 2> $S/agy/review-$n.err
jq -r .response $S/agy/review-$n.json > $S/agy/review-$n.md
wc -c $S/agy/review-$n.md
