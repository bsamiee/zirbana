BASE: `HEAD` at 4458b15. HEAD has since moved to f63f0d1, and `own.patch` still applies cleanly there.

# Rebuild of the snapshot driver (slice S7)

`own.patch` holds my hunks alone. The checkout files also hold S9's hunks (`epoch` and `served`), and mine sit beside them through a three-way merge. I did not touch `served`, so finding F4 is left to S9.

## 1. Per file

**`crates/drivers/src/git.rs`**: writes a working tree as one Git tree, then its ref and its commit.
- **Unmerged paths:** one pass over the index refuses an unmerged path outside the pathspecs (new `Unbuilt::Unmerged`). The same pass refuses a tracked large-file-storage path inside them. Two passes were folded into one, and `index_entries_with_paths` is no longer called.
- **Index changes:** the four-arm `ChangeRef` match became gix's `rhs_fields()` or `location()`. Renames are off, so a rewrite never arrives.
- **Gitlinks:** a gitlink now enters as its commit, with no `find_header` call.
- **Disk pass:** the removal arm folded into the general path. The untracked-file storage check moved inline, so the `added` vector is gone.
- **Submodules:** status is read whole (`Submodule::Given { ignore: Ignore::None }`). A moved submodule takes `checked_out_head_id` unless its own `ignore` is `all`, which is what `git add` does.
- **Submodule remotes:** each gitlink in the written tree, inside the pathspecs, is checked against the remote in that tree's `.gitmodules`. One that is not `http`, `https`, or `git` is refused (new `Unbuilt::Unreached`).

**`live-tests/tests/snapshot_equals_git.rs`**:
- Six new cases compared against Git: `core.fileMode=false`, `core.symlinks=false`, a staged submodule move, a move under `diff.ignoreSubmodules`, `ignore=all` in `.gitmodules`, and a conflict inside the paths.
- The two refusal tests became one table of nine named cases.
- One new test checks that a moved submodule is stated by its commit.
- Fixtures now use a reachable `.gitmodules` URL.

## 2. Counterfactual
The design stays as one status pass over index changes, one over the disk, and the tree editor. `written` stays one function because Rasm's `single_reader` lint refuses one-reader helpers. It departs from the old form in two ways: the index is read once, and refusals are read from the written tree's own `.gitmodules`, which is what the builder sees.

## 3. Capabilities
- **Before:** gitlinks raised an error when staged and were reported with a directory's size. Submodule dirt was hidden by configuration. Unmerged paths outside the pathspecs kept HEAD's version silently. The `core.fileMode` and `core.symlinks` branches had no test.
- **After:** all of these are handled. New gix members called: `ChangeRef::rhs_fields`/`location`, `status::Submodule::Given`, `submodule::Status::{checked_out_head_id, changes}`, `Repository::submodules`, `Submodule::ignore`, `gix::submodule::File::from_bytes`/`names`/`path`/`url`, `Tree::find_entry`/`lookup_entry`, and `Pathspec::is_included`.
- **Still absent:**
  - A Jujutsu workspace (DESIGN:833): `jj` is not installed here and `jj-lib` is not in the ledger.
  - A folder that is no Git repository (DESIGN:840): it needs the engine's home as a parameter, which changes the `snapshot` signature S9 calls.
  - Reachability of nested submodules.

## 4. Review findings
- **F1:** applied. Git 2.56.1 refuses to write a tree from such an index. Case `unmerged_outside`: red before the fix, red under break after.
- **F2:** applied, as `Entered::{Blob { size }, Commit { id }}`. Cases `submodule_staged` and `a_snapshot_states_a_moved_submodule…`: red before.
- **F3:** applied, and made exact. A probe showed `git add -A` ignores `diff.ignoreSubmodules` but follows `.gitmodules` `ignore=all`. Both hold now, and dirt is refused whatever either setting says.

## 5. Public shapes and decisions
- **Changed shapes:** `Snapshot::entered` is now `BTreeMap<BString, Entered>`, a new public `Entered`, and new variants `Unbuilt::{Unreached, Unmerged}`. The only reader at HEAD is the snapshot live test; S9's code reads no `entered`.
- **Decision [354], text to append:** "; a submodule's gitlink follows its checkout unless its own `ignore` is `all`, as `git add` does whatever `diff.ignoreSubmodules` says, its status read whole, and an unmerged path outside the pathspecs is refused, since `git write-tree` refuses it"

## 6. Live cases and checks
- **Live cases:** 34 of 34 `snapshot_equals_git` cases pass. Trial 31 ran 0.100 s limited and 0.238 s whole. Under load averages near 40, HEAD's times ranged 0.091–0.407 s against 0.100–0.197 s after, so no regression shows.
- **Checks** on a fresh export of HEAD with `own.patch`, each exit 0: `cargo metadata --locked`, fmt, clippy, workspace dylint, doc, nextest (26 passed), and `xtask check`.
- **No TypeScript or Python** changed.

## Breaks
- **Before:** 12 caught; the `core.fileMode` and `core.symlinks` breaks were not caught (green).
- **After:** all 21 caught, including the two new mode cases and seven breaks of new behaviour. The table is in `breaks.tsv`.

## Spec contradiction
DESIGN:839 refuses an unreachable submodule only inside an app's paths. But BuildKit runs `git submodule update --init --recursive` over the whole checkout unless the source URL says `submodules=false` (`buildkit@v0.35.1 source/git/source.go:1292`, `dockerfile2llb/convert_copy.go:176`). So an unreachable submodule anywhere in the tree fails every fetch. The fix belongs to S9's `SOURCE` URL: `submodules=false` wherever no gitlink lies inside the paths. I wrote no test for this.

## Machine state
`~/.ssh/sockets` gained one control socket during the run; none of my commands opened SSH. launchd differs only by transient `mdworker` jobs.

Unverified: a builder fetching a submodule through `https` with no session. Settle it with S9's `image_builds_over_grpc` case over a repository holding a public submodule.

Files are in /private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/rebuild-07-snapshot:
- own.patch
- breaks.tsv
