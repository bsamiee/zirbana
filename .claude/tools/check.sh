#!/bin/bash
# usage: check.sh <name> -p <package>... -- <path>...
#        check.sh <name> --prepare -- <path>...
# An agent's checks, once, at its end: the named paths of the project laid over an export of HEAD in the agent's own folder, with a build
# folder of its own cloned copy-on-write from a warm one's registry crates, so the checks see committed code and the agent's work and nothing
# another agent has half written. Prints each command with its exit status and last lines. The gate of verify.sh alone lands work.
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
# Every file of the last run goes but the build folder and the two environments, then HEAD, then the named paths as the project holds them now.
find "$C" -mindepth 1 -maxdepth 1 ! -name target ! -name .venv ! -name node_modules -exec rm -rf {} +
git -C "$R" archive HEAD | tar -x -C "$C"
for p in ${paths[@]+"${paths[@]%/}"}; do # A trailing slash would make rsync lay the folder's contents over its parent, deleting its siblings there
  if [ -e "$R/$p" ] || [ -L "$R/$p" ]; then mkdir -p "$C/$(dirname "$p")"; rsync -a --delete "$R/$p" "$C/$(dirname "$p")/"; else rm -rf "${C:?}/$p"; fi
done
cd "$C" || exit 2
mise trust -q . 2> /dev/null
# Cargo keeps a cloned workspace crate whose sources did not change, with the warm folder's paths compiled in (`CARGO_MANIFEST_DIR`,
# `CARGO_TARGET_TMPDIR`, `CARGO_BIN_EXE_*`), so its tests would read and write the gate's copy: the clone keeps the registry's crates alone.
warm=$S/verify/target; [ -d "$warm" ] || warm=$R/target
if [ ! -d target ] && [ -d "$warm" ]; then cp -c -R "$warm" target; cargo clean -q --workspace; fi
echo "[check] base $(git -C "$R" rev-parse --short HEAD), paths: ${paths[*]:-none}"
if [ $prepare -eq 1 ]; then echo "[check] prepared $C"; exit 0; fi
failed=0
ran() {
  echo "[check] $ $*"
  "$@" > "$C/check.log" 2>&1; code=$?
  tail -6 "$C/check.log"; echo "[check] exit=$code"
  [ $code -eq 0 ] || failed=1
}
flags=(); for p in "${packages[@]}"; do flags+=(-p "$p"); done
# The engine's `emit` tests run each fixture's definition against the built declaring package and the Python environment, which the gate builds
# before its tests, so this copy builds both as the gate does.
case " ${packages[*]} " in
  *" zirbana-cli "*)
    ran pnpm install --frozen-lockfile --prefer-offline
    ran pnpm exec tsc --build tests/fixtures
    ran uv sync --directory packages/python/zirbana
    ;;
esac
ran cargo fmt --all --check
ran cargo clippy "${flags[@]}" --all-targets
# The gate's own command: `--lib` refuses a package with no library, `zirbana-cli` among them, where the workspace holds one.
ran cargo dylint --all --workspace --fail-on-no-libraries -- --lib --bins --tests
ran cargo doc "${flags[@]}" --no-deps --document-private-items
ran cargo nextest run "${flags[@]}" --no-tests pass -E 'not test(metrics_match_their_snapshot)'
case " ${packages[*]} " in *" zirbana-worker "*) ran env RUSTFLAGS= cargo +stable check -p zirbana-worker --tests --config 'build.fingerprint="mtime"' ;; esac
# A manifest, the lockfile, or a ban list among the paths brings the bans and the unused dependencies, as the gate runs them, and the
# generated files are compared always.
case " ${paths[*]:-} " in
  *Cargo.toml* | *Cargo.lock* | *deny.toml*)
    ran cargo deny check -D warnings
    ran cargo shear --deny-warnings --check-test-targets --exclude zirbana-worker
    ran cargo shear --deny-warnings -p zirbana-worker
    ;;
esac
ran cargo xtask check
# The build folder goes at the end: a clone costs under a minute, and a kept one cost the disk of every agent of a day.
rm -rf "$C/target"
echo "[check] done failed=$failed"
exit $failed
