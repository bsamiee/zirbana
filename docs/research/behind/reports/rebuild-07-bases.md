BASE: `HEAD` at a51ae49 when S9 landed. The final checks ran on a fresh export of 1552391 with own.patch applied.

## rebuild-07-bases report

All checks on HEAD 1552391 with own.patch applied exit 0, live cases pass on arm64, and all 30 breaks are caught after the rebuild. own.patch is not landed. One live case could not run (see Unverified).

**What each file is for now**
- `crates/catalog/src/bases/closure.rs`: the one entry point, `closure(base, snapshot, run)`, plus `Closure`, `Images`, `Evaluation` and `ClosureError`. The new `stubs` and `images` fields make a closure carry its toolchain.
- `bases/node.rs`, `rust.rs`, `python.rs`, `dotnet.rs` are new, one reader per base, each holding its pins as constants. The split came from the `single_reader` lint and the 400-line rule: closure.rs had reached 511 lines.
- `bases.rs`: `dockerfile` no longer returns an error, and the new `bases(&Build)` names each image a Dockerfile's stages use.
- The new `crates/drivers/src/docker/context.rs` (`evaluated`) runs a tool in a container: it pulls the image by digest, uploads the manifests as one archive, runs the command, reads stdout and removes the container on every path.
- `solve.rs`: `App` takes `bases`, and the parsing of `FROM` lines is gone.
- The `*.pin` files are deleted, per your instruction that pins become constants.

**Public shapes changed, with their readers updated**
- `pnpm` and `cargo` are replaced by `closure(...)`.
- `Closure` gains `stubs` and `images`.
- `dockerfile` returns `String`.
- New: `Images`, `Evaluation`, `Roll`, `bases`, and `DriverError::Evaluated`.
- `ClosureError` renames `Lockfile`/`Manifest` to `Yaml`/`Toml` and adds `Json`, `Global`, `Unpinned { range }` and `Unrolled { version, roll }`.
- Readers changed: `tests/src/bases.rs`, both live files, `cli/main.rs` (exit-code arm), `ready_holds_until_the_probe_passes.rs`.

**KNOWN items and report findings**
- **uv and .NET closures (F7):** now read by their own tools.
  - uv: `uv export --only-emit-local --format pylock.toml`, once for the app and once for the whole workspace.
  - .NET: `GenerateRestoreGraphFile` for the projects, then `-preprocess` for the files they import.
  - The live test checks both against the closures their manifests state, and checks pnpm's reading against `pnpm list` (trial 29).
  - Not done: keeping readings under the manifests' tree ids, because nothing would read that cache yet.
- **`engines.node` and `global.json` (F8):** both now choose pins. Node uses the `nodejs-semver` crate's ranges over pins for 26.13.1, 24.22.3 and 22.23.5. .NET applies the documented `rollForward` rules over SDK 11.0.100 and 10.0.404, and accepts comments in `global.json` through `jsonc-parser`. The live `lone` app states `^24` and printed `lone 1 on 24`.
- **pnpm app at the workspace root (F5):** accepted. A lone package uses `pnpm prune --prod`, because `pnpm deploy` refuses a package outside a workspace (I tried it).
- **Cargo root package stub (F6):** fixed. Every target a manifest declares without a `path` gets a stub, and the root package gets `src/lib.rs`. I refused F6's other half: targets with an explicit `path` need no stub. Cargo accepted those with the file missing, and a test now checks the stubs with `cargo metadata`.
- **amd64:** all five bases built and ran under emulation before S9 landed. Since S9, solve builds for the daemon's own architecture only.

**Live results:** all 13 selected cases passed except one. The machine case of `image_builds_over_grpc` errors with `ZIRBANA_TRIAL_MACHINE` unset, so it never ran.

**Decision and plan text to amend**
- DESIGN 09.1: "Base images are pinned by digest as typed constants of the module that reads each base, a row per supported toolchain line, and the driver pulls each that `bases` names before a build".
- Decision [524]: replace `crates/catalog/src/bases/*.pin` with "the pin constants of `crates/catalog/src/bases/{node,python,dotnet,rust}.rs` and `FILE_SERVER` of `bases.rs`".
- phase-07-plan 04.8 [02]: replace "over the snapshot fetched by Git" with "over the snapshot's manifests laid into the created container as one archive, since the uv image holds no `git`".
- New ledger row: `nodejs-semver` 7.0.0 with `serde`, for npm ranges. `jsonc-parser` is now used in catalog too.

**Caveats**
- Under `patch`, `global.json` takes the newest SDK in the feature band rather than the exact stated version. The result is the same only while each band holds one pin.
- ARCH 02.2 and DESIGN 09.1 say readings are kept under tree ids; the code does not do that.

**Machine:** Colima, `~/.lima`, `~/.docker` and launchd jobs match their state before the run.
- Images pulled: `node:24.22.3-slim` and a new tag listing for `uv:0.13.10` and static-web-server.
- The amd64 trial also pulled amd64 copies of debian 13.8, node 26 and 24, uv, rust 1.100.0, the .NET 11 SDK and runtime-deps, and static-web-server.
- Removed: only the `zirbana-trial-bases:*` tags.
- No prune was run.

**Unverified:**
- That pnpm switches itself to the version `packageManager` states. Settles with: a build of a repo stating another pnpm version.
- The machine case. Settles with: `ZIRBANA_TRIAL_MACHINE=... cargo nextest run -P live -E 'test(an_app_builds_on_a_machine)'`.
- Builds for amd64 through solve, once the registry slice's platform field lands.

**Next to rebuild:** the evaluation cache under manifest tree ids in `context.rs`. It needs a store consumer from plan/apply first.

Files are in `/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/rebuild-07-bases/`:
- own.patch
- breaks.tsv
- checks.sh
- machine-before.txt
- machine-after.txt
