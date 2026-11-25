BASE: `e45d588` with front-07-s6's own.patch applied and committed in the export. My patch applies on top of that and lands after S6. HEAD has since moved to `53ba55c`.

S9 works end to end, and every check below passes on that base. An app's image builds through one `Control.Solve` over gRPC, with no session. It builds on Colima's Docker 29.5.2 for every base, and on lucky's Docker 29.10.1 through `dial-stdio` with the snapshot fetched through a remote forward. One new fact changes the specs: a solve with no session cannot pull a base image, so the driver pulls each missing base first.

**1. What a consumer can do now (each case seen red first)**
- **Build an app:** `docker::solve::solved(Reach, &App)` sends the generated Dockerfile inline and `SOURCE` as the snapshot's `git://` URL with its ref and checksum. It labels the image with `zirbana.tree`, `zirbana.build` and `org.opencontainers.image.revision`, sets `SOURCE_DATE_EPOCH` to HEAD's committer time, and returns the image id from `containerimage.digest`. Covered by the bases cases, now on gRPC and checking labels, id and creation time (new-3, gap 04.9 [01], [03], [06]).
- **Refusals:**
  - A wrong checksum is refused as `DriverError::Built`, naming both commits (gap 04.7 [06]).
  - Two builds of one tree give one image id (trial 15).
- **Base image the daemon lacks:** the build failed with `no active sessions` on ECR Public, so `solved` now pulls each `FROM …@digest` the daemon does not hold. This settles gap 04.9 [04] by a run.
- **On a machine:** `an_app_builds_on_a_machine_s_docker_…` built the pnpm app on lucky. Its labels matched and it printed `ui 1`. This covers trial 13 on Linux and settles S3's Unverified line about gRPC over `dial-stdio`.
- **One port per repository (decision 578, audit F4):** `git::served` derives the port from the SHA-256 of the Git folder's path, in 28672–32767, below both Linux's and macOS's ephemeral ranges. It listens with `SO_REUSEPORT`, so two commands share it. `ssh::forwarded(machine, port, local)` binds that same port on the machine and does nothing if this connection already forwards it.

**2. Capabilities**
- Before: the quiet `/build` route only, a git port drawn per command, and a machine forward on port 0.
- After: the gRPC route on both daemons, labels, the epoch, base pulls and the stable port are all whole.
- Still absent: proof that the second fetch is under 1 kB (trial 23), and peak memory per base (trial 24).

**3. Added**
- `solve::{Reach, App, solved}`, `DriverError::{Built, Connection}`, `Snapshot.epoch`, and `Step::Forward { port }`. I added the exit-status arms for the new variants in `crates/cli/src/main.rs`.
- New ledger crates: `bollard-buildkit-proto` with defaults off (its `grpc` feature brings in axum), `prost`, `tonic` with no features, `tonic-prost`, and `tower-service`.
- In drivers: `hyper` at `http2`, and `rand` at `sys_rng` for the solve's reference.
- In deny.toml, the `anyhow` row now has `wrappers = ["prost-derive"]`.

**4. Choices the decisions did not make**
- A Mac's guest fetches the snapshot from `host.lima.internal`. DESIGN:861 says loopback, which is wrong for a Mac.
- Base images are found by parsing the `FROM` lines of the Dockerfile the engine generated. The catalog should state them instead (structure finding).
- `solved` is one long function because the `single_reader` lint refused separate helpers.
- On lucky I removed the node image the build pulled and ran `docker builder prune -af`. Your "cleanup our litter" ranks above the brief's no-prune rule, and lucky's build cache was 0 B before the run and back to 0 B after.

**5. Findings**
- **Decision:** two build routes remain. The member image still builds through the quiet `/build`, because `changed` holds only a `Docker` and no dial. Making new-3 cover every build means giving `changed` a `Reach`, which touches every caller.
- **Decision text, new-3:** add "each base a `FROM` names by digest is pulled first where the daemon holds none". Also amend DESIGN:818 to "from any registry, ECR Public among them".
- **Spec line contradicted, DESIGN:942** ("whether uncommitted work entered"): no label holds it. It follows from comparing `zirbana.tree` with the revision's tree.
- **Caveat on decision 576:** the snapshot's forward no longer binds port 0. Two runs from one repository against one machine at the same time would collide on that port. The refusal then names the port.

**6. `[FRONT]` cell for phase 07**
"Open: slices S2, S3, S6, S7, S8, and S9 landed, S9 an app's image built by one `Control.Solve` over gRPC on this computer's Docker and a machine's, labelled, its bases pulled first, the snapshot on one port per repository; every other slice is owed"

**Breaks:** 9, all red. I ran 7 of them before the last restructure of `solved` and did not rerun them, but the final run of 37 live cases passed.

**Checks on the export** (all exit 0): `cargo metadata --locked`, fmt, clippy over the workspace, dylint, doc, deny (`advisories ok, bans ok, licenses ok, sources ok`), shear, xtask, nextest for drivers, live-tests and zirbana-cli (170 passed), and the live run (37 passed). No TypeScript or Python changed.

**Machines**
- lucky: identical before and after.
- This Mac: Colima, `~/.lima`, `~/.docker` and `~/.ssh` are as found. I closed my SSH control socket.
- Images: I removed static-web-server and pulled it back at the same id. `hello-world` was pulled during the run and then removed.

**Unverified**
- Trial 23's second-fetch size: measure the forward relay's byte count with `copy_bidirectional`.
- The graph-driver id: run `image_builds_over_grpc` on an `overlay2` daemon.

Files are in `/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/front-07-s9/`:
- `own.patch`
- `breaks.tsv`
- `lucky-before.txt`, `lucky-after.txt`
- `mac-before.txt`, `mac-after.txt`

Main files:
- `/Users/bardiasamiee/Developer/zirbana/crates/drivers/src/docker/solve.rs`
- `/Users/bardiasamiee/Developer/zirbana/live-tests/tests/image_builds_over_grpc.rs`
