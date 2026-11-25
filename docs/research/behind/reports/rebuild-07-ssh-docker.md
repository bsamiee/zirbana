BASE: HEAD 8c58eaf (work started at a51ae49 and was re-stacked onto each landing). The patch is `/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/rebuild-07-ssh-docker/own.patch`. It applies on 8c58eaf and touches 36 files. I edited nothing in the checkout; the session lands the patch. On 8c58eaf with the patch, every check exits 0: `cargo metadata --locked`, fmt, `cargo test --no-run --workspace`, clippy, dylint, doc, deny, shear, xtask, and nextest of drivers, cli, live-tests, tests, planner and catalog (2481 passed).

**Per file**
- **`docker.rs`**: `Docker` is now the driver's own handle. It holds bollard's client, which callers still reach through `Deref`, and where its daemon is (a socket or a machine). Both HTTP/1 and the gRPC build open their streams through one `opened` function.
  - The quiet `/build`, `docker::built`, the `outputs` rewrite of the request and `EXPORTED` are gone.
  - `changed` builds the member's image through the same solve as an app's.
  - One `pulled` function serves the registry route, the solve and `context::evaluated`, which had three copies of the pull.
  - `with_timeout` keeps the daemon with the client.
- **`solve.rs`**:
  - `built(&Docker, &App)` replaces `solved(Reach, &App)` and keeps `bases` and `platform`; `Reach` leaves.
  - A new `solved(docker, dockerfile, bases, attributes, name)` serves both build routes.
  - Bases are pulled for the stated platform and the daemon's own.
  - The lint refused `definition` and `called` as one-reader helpers, so they sit inside `solved` as blocks.
- **`ssh.rs`**:
  - `ran` sends its input while it reads output, so the deadlock of review F1 is gone.
  - Connect and authentication sit under one 30 s bound, with `nodelay` on.
  - The connection offers only the kept host key's algorithm.
  - A stated forward port is taken as bound: OpenSSH answers it with no port, which the old code stored as port 0.
  - A port that another connection holds now waits for it instead of failing; this closes the two-runs collision.
  - The relay connects before it accepts and rejects with `ConnectFailed`.
  - A failing `dial-stdio` ends its stream naming its exit and stderr. Its channel is closed on drop by a `DropGuard`.
- **`docker/install.rs` → `docker/access.rs`**.
- **`docker/guest.rs`**: Lima's pin is now the typed const `LIMA`. `lima.pin`, `planner::guest::pinned`, `Unmet::Unpinned` and their tests leave.
- **`fetch.rs` / `secrets.rs`**: they share one HTTPS client, `fetch::client()`.
- **`deny.toml`**: adds a `russh` wrapper row.
- **`live-tests`**:
  - New `ssh_holds_a_bare_machine.rs` runs against OpenSSH on a bare Lima guest.
  - `image_builds_without_session.rs` leaves. Its two refusal cases and its cache-mount case moved to `image_builds_over_grpc.rs`, which also gains trial [23].
  - Tests reach Docker through the driver, so bollard's `http` and `pipe` features leave live-tests.
  - The member's build test calls `solved` with `no-cache`.

**Counterfactual**: one handle that dials, two protocols over it, one build route. The result matches it. It departs where clippy requires inherent `with_timeout`, and where the lint refused splitting `solved` by job.

**Capabilities now called**: russh's `Channel::split`, `ChannelOpenHandle::reject`, `Preferred` and `nodelay`; `tokio_util` `StreamReader` and `either::Either`; `tokio::io::join`; `core::mem::DropGuard`; `derive_more::Deref`.

**KNOWN items**
- **Two build routes**: closed. The member's image built by the solve reached the pin's arm64 digest `sha256:5dc99781…` twice from nothing, in 36.4 s and 79.7 s.
- **FROM parsing**: closed by the bases rebuild, kept as written.
- **Two runs colliding on one port**: closed. In the bare-machine case the second connection's forward bound after the first connection ended, about 3 s.
- **Trial [23]**: through the forward, a first fetch took 16,784,984 bytes and a second after one changed file took 1,371.
- **Trial [24]**: still owed, `live-tests/tests/bases_build_an_app.rs`. No smallest machine is held, and lucky's memory includes the owner's own services.
- **Breaks**: all nine of the image build's breaks ran red on HEAD before and on the rebuild after.

**review-07-ssh (REPORTS)**
- **Applied**: F1, F2 (except RSA), F4, F6 and F7's deny row.
- **F3** is applied for the stderr half; the queryless `/build` URI is moot now that the route is gone.
- **Refused**:
  - F2's `rsa` feature: rented host keys are Ed25519 (new-6).
  - F4's `try_into_panic`: `discarded_error` refuses that form.
  - F5's sudo-for-root: decisions new-7/new-9 state it.
  - F5's decoupling of `connected` from `Ssh`: no reader before S4.
  - F7's `Arc<str>` host: it changes only an allocation on the failure path.

**review-structure-engine (REPORTS)**
- **Applied**: F3's driver half, F8 and F9.
- **F8 (also fixed)**: the stale `docker.pin` mention.
- **Owed**:
  - F7, folding the driver crate's eleven error types into one. It spans every driver module and the exit mapping in `crates/cli/src/main.rs`.
  - The F6 cleanup fix in `live-tests/tests/registry_reaches_a_machine.rs`, whose case moved there from trial 06 before my fix landed.

**Public shapes changed**: `zirbana_drivers::docker::Docker` (every reader compiles through `Deref`), `docker::built` removed, `solve::{Reach, solved}` → `solve::{built, solved}`, `docker::install` → `docker::access`, `planner::guest::pinned` removed, `guest::LIMA` added.

**Amended decision texts**
- **[482]**: "…builds the catalog's Dockerfile by one `Control.Solve` of BuildKit over gRPC with the `moby` exporter where neither answers…"
- **[394]**: "every build without a session is one `Control.Solve` (new-3)."
- **[413]**: "…pinned as the const `LIMA` of `crates/drivers/src/docker/guest.rs`…"
- **[576]**: adds "connects and authenticates within 30 s with `TCP_NODELAY`, offering the kept key's algorithm alone; a stated forward port is the port bound; a port another connection holds is waited for; a failed `dial-stdio` ends its stream naming its stderr".

**Open rows and ledger**
- **Open row [120]**: closes: "one route, `Control.Solve`, serves the member's and every app's build."
- **Ledger row [14]**: live-tests now adds no bollard feature.

**Breaks**: 14 rows in `breaks.tsv`, all red after. The five SSH breaks ran after only. The bare-machine case is new; on HEAD's driver it failed first at `HostKey`.

**Live cases**
- **Passed on the stack**: the image-build, bases, registry and SSH cases (24/24 on the stack), and the bare-machine case.
- **Exec and dial-stdio times on lucky**: 0.24–0.33 s after, against 0.24–0.88 s on HEAD.
- **Blocked**: the member cases run through `changed` (`with_no_registry_answering…`, `…another_digest_is_refused…`). Another agent's running containers hold the pinned image.

**Spec lines that now differ from the code**
- `docs/ARCHITECTURE.md:115` ("quiet call… or buildx")
- `docs/research/build-input.md` §17 ("the trial stays as a case…")
- `docs/DESIGN.md:1639` (`lima.pin`)

**State left behind**
- On lucky I removed the two base images my builds pulled. 553 MB of BuildKit cache from the builds stays, since no prune was allowed.
- On this computer I pulled and removed no image of my own, and Colima, `~/.lima` and launchd are as found. `~/.ssh/sockets` dropped from 4 entries to 2, which looks like control-socket expiry.
- `tests/src/apps.rs` fails at HEAD because proptest found the key `dyn`; it is not my file.

**Unverified**
- The member cases through `changed`: `cargo nextest run -P live -E 'binary_id(zirbana-live-tests::member_image_reaches_one_digest)'`.
- The amd64 member build and the ported cache-mount case, which prunes a build cache: `cargo nextest run -P live -E 'test(/cache_mount/)'`.
