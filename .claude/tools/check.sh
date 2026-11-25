#!/bin/bash
# usage: check.sh <name> -p <package>... -- <path>...
#        check.sh <name> --prepare -- <path>...
# An agent's checks, once, at its end: the named paths of the project laid over an export of HEAD in the agent's own folder, with a build
# folder of its own cloned copy-on-write from a warm one, so the checks see committed code and the agent's work and nothing another agent
# has half written. Prints each command with its exit status and last lines. The gate of verify.sh alone lands work.
# With --prepare it lays the folder out, prints its path, and stops, for a test an agent must see red, a break, or a live case run there;
# the build folder then stays until the checks, which remove it.
set -uo pipefail
R=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
S=${ZIRBANA_SCRATCH:?set ZIRBANA_SCRATCH to the scratchpad folder of the session}
name=${1:?usage: check.sh <name> -p <package>... -- <path>...}; shift
packages=(); paths=(); side=packages; prepare=0
for a in "$@"; do
  case "$a" in --prepare) prepare=1 ;; -p) side=packages ;; --) side=paths ;; *) if [ $side = packages ]; then packages+=("$a"); else paths+=("$a"); fi ;; esac
done
[ $prepare -eq 1 ] || [ ${#packages[@]} -gt 0 ] || { echo "check.sh: no package named after -p"; exit 2; }
C=$S/agents/$name/check
mkdir -p "$C"
# Every file of the last run goes but the build folder, then HEAD, then the named paths as the project holds them now.
find "$C" -mindepth 1 -maxdepth 1 ! -name target -exec rm -rf {} +
git -C "$R" archive HEAD | tar -x -C "$C"
for p in ${paths[@]+"${paths[@]}"}; do
  if [ -e "$R/$p" ]; then mkdir -p "$C/$(dirname "$p")"; rsync -a --delete "$R/$p" "$C/$(dirname "$p")/"; else rm -rf "${C:?}/$p"; fi
done
if [ ! -d "$C/target" ]; then
  warm=$S/verify/target; [ -d "$warm" ] || warm=$R/target
  if [ -d "$warm" ]; then cp -c -R "$warm" "$C/target"; fi
fi
cd "$C" && mise trust -q . 2>/dev/null
echo "[check] base $(git -C "$R" rev-parse --short HEAD), paths: ${paths[*]:-none}"
if [ $prepare -eq 1 ]; then echo "[check] prepared $C"; exit 0; fi
failed=0
ran() {
  echo "[check] $ $*"
  "$@" > "$C/check.log" 2>&1; code=$?
  tail -6 "$C/check.log"; echo "[check] exit=$code"
  [ $code -eq 0 ] || failed=1
}
ran cargo fmt --all --check
for p in "${packages[@]}"; do
  ran cargo clippy -p "$p" --all-targets
  ran cargo dylint --all -p "$p" --fail-on-no-libraries -- --all-targets
  ran cargo doc -p "$p" --no-deps --document-private-items
  ran cargo nextest run -p "$p" --no-tests pass -E 'not test(metrics_match_their_snapshot)'
done
# A manifest or a ban list among the paths brings the bans, as the gate runs them, and the generated files are compared always.
case " ${paths[*]:-} " in *Cargo.toml*|*deny.toml*) ran cargo deny check -A unused-wrapper -A license-not-encountered ;; esac
ran cargo xtask check
# The build folder goes at the end: a clone costs under a minute, and a kept one cost the disk of every agent of a day.
rm -rf "$C/target"
echo "[check] done failed=$failed"
exit $failed
