BASE: HEAD `a51ae49`. This review changed no file. I loaded `rust:coding` but not its references, and did not load `code:refactor` or `code:test`, so this pass covers structure only. Paths are at BASE.

**Target files, by group**
- planner: `access`, `deadline`, `guest` and `probe` are the pure half of the Docker driver; **change** (F3). `share` **change** (F2). `supervisor` **change** (F4). `docker`, `machine`, `plan`, `secrets`, `session`, `tend`, and `supervisor/{launchd,systemd}` **keep**. `probe.pin` (owner choice, F8).
- drivers: `procedure`, `postgres`, `valkey` and `seaweedfs` **change** (F2). `docker/install` **change** (F3). `tend` **change** (F5). `secrets` **change** (F9). `docker/lima.pin` **change** (F8). `docker`, `docker/{deadline,guest,probe,removal,solve}`, `fetch`, `git`, `machine`, `ssh` and `supervisor` **keep**, apart from where their errors live (F7).
- store: `file.rs` **change** (F7). `bucket` and `record` **keep**.
- executor `lib.rs`: **change** (F10).
- cli: `commands/plan.rs` and `commands/tend.rs` **change** (F6). `apply`, `emit`, `session`, `main`, `resources` and `resources/cargo` **keep**.
- worker: `decisions.rs` **change** (F11). `memory`, `postgres` and `postgres.sql` **keep**.
- Test trees: `live-tests/tests/*`, `crates/worker/tests/*` and `crates/cli/tests/*` **change** (F1).

**Findings, ranked**

**F1 structure** – `live-tests/Cargo.toml:7-41`. Commit `f247862` merged the live cases into one binary. Fronts since then added nine separate targets, and each restates helpers it cannot reach in `support.rs`:
- the `docker context inspect` lookup appears in 9 files: `parts_start_under_up.rs:62` and `shares_of_valkey_and_seaweedfs.rs:75` copy `support::socket` (`support.rs:41`);
- the test Docker is reached two ways: `connect_with_host` (`bases_build_an_app.rs:91`, `image_builds_without_session.rs:32`) and the engine's `reached`;
- `local_runs_unchanged.rs:82` runs `cargo build` by hand, where `support::built` exists.

The three test trees also use three layouts: worker has `[[test]] worker` at `tests/main.rs`, live-tests has `[[test]] live` at `tests/live.rs` plus nine targets, and cli has four auto-found binaries. Under `live-tests/tests`, a `<case>/` folder is a module in one place (`here/`) and a fixture tree in others (`bases_build_an_app/`, `engine_binary_arrives/`, `systemd_keeps_a_unit/`).

**F2 structure** – `drivers/src/{procedure,postgres,valkey,seaweedfs}.rs`. One driver concern, the share procedure, is spread over four top-level files. The rule at `ARCHITECTURE.md:513` (rule [02], "one driver: one folder") calls for one folder, and the pure half is a different module, `planner::share`. Names also differ for one job:
- What a driver observed of one share is `Observed` for PostgreSQL, `Objects` for SeaweedFS, and a bare map of `User` for Valkey.
- The pure plan functions are `planned`, `users` and `calls`.
- The functions that carry a plan out are all `created` (`postgres.rs`, `valkey.rs:63`), though they also retire roles and turn users off.

**F3 structure** – a pure half and its driver sit at different paths:
- `planner::{access,deadline,guest}` pair with `drivers::docker::{install,deadline,guest}`.
- `planner/docker.rs` is 516 lines, past rule [09] at `ARCHITECTURE.md:520`, and `probe` reads only that module.
- The driver file is called `install` but its function is `accessed`, and the pure half is `access`.

**F4 structure** – `planner/supervisor.rs:393-412` and `:619-635`. The supervisor module holds the layout of the engine's whole folder (`Own`, `kept`, `OWN`). That layout includes deadlines, session sockets and engine copies, and is read by `guest`, `tend`, cli `session` and drivers `tend`, none of which are supervisor jobs.

**F5 reduction** – `drivers/src/tend.rs:147-188`. The sweep module holds `current` and `copied`, the engine's install of itself, and `supervisor.rs:47` imports them. `supervisor::placed` and `supervisor::same` already do the same job for a daemon's upload.

**F6 structure** – cli. `SYSTEM`, `runtime` and `processors` sit in `commands/plan.rs:41-121`, yet the `session` and `tend` commands read them. `commands::tend::tend` breaks the `run` name every other command entry uses.

**F7 structure** – error types. `ARCHITECTURE.md:535` says each crate has one error type, and `rust:coding` [04.2] says the same. The code has:
- planner: 6 error types;
- drivers: 11, under two naming paradigms (`DriverError`, `JobError` beside `Unmet`, `Unfetched`, `Unread`);
- worker and cli: 2 each.

`DriverError` is defined in `docker.rs`, but `machine.rs:9` and `tend.rs:27` return it. `StoreError` is defined in `file.rs:20` and imports the bucket's `Holder` and `Unit` only for its `Held` variant.

**F8 fault, then an owner choice**:
- Fault: `member_image_reaches_one_digest.rs:9` names `crates/drivers/src/docker/docker.pin`, which does not exist.
- Fault: five sites read `lima.pin` through a `../../crates/drivers/...` path (`tests/src/guest.rs:354`, `baseline_converges.rs:197`, `guest_starts_under_its_home.rs:65,79`, `lima_alone_runs_docker.rs:98`).
- Owner choice: pins come in three forms – a one-line text file (`probe.pin`), a hand-parsed per-architecture table (`lima.pin`, read by `guest::pinned`), and Rust constants (`access.rs` `SCRIPT`, `SCRIPT_SHA256`, `RELEASE`).
  - (a) Every pin becomes a typed `const`. This removes the 12 `.pin` files and `pinned`, and amends decisions 223, 413 and 540.
  - (b) Keep the files and move `lima.pin` beside `planner/src/docker/guest.rs`, exposed as one `const`.

**F9 reduction** – `drivers/src/fetch.rs:62` and `drivers/src/secrets.rs:67` build the same HTTPS client on every call. `secrets` should call one `fetch::client()`, the same form as `store::bucket::client` at `bucket.rs:134`.

**F10 decision** – `executor/src/lib.rs:13` carries out only the containers' `Steps`. `commands/apply.rs:86-108` carries out the guest, the engine's install, the timer and the daemons inline in the binary, with no test of that order. This contradicts `ARCHITECTURE.md:82`. The diagram's missing executor→drivers edge is why the closure form exists.

**F11 structure** – `worker/src/decisions.rs` (400 lines) holds the binding contract's messages (`Open`, `Source`, `Message`, `Envelope`, `Poll`, `Reason`) beside the pure decisions. The tests already split `messages.rs` from `decisions.rs`, and the calls of decision 640 will add more messages.

**Change plans**, each landing in order:
1. **F1:**
   - live-tests: move `tests/live.rs` to `tests/live/main.rs`, add the nine targets as `mod` lines with `#[cfg(target_os = "macos")]` on `local_runs_unchanged`, and put the union of features in the root.
   - Move the fixture trees to `live-tests/fixtures/<case>/` and update the `CARGO_MANIFEST_DIR` joins (`bases_build_an_app.rs:111`, `engine_binary_arrives.rs:193`, `systemd_keeps_a_unit.rs:430`).
   - Delete the restated socket/docker helpers so every case uses `support::socket` plus `drivers::docker::reached`, and drop `autotests` and all ten `[[test]]` rows.
   - Worker: move `tests/main.rs` and its modules, `messages/` and the proptest regressions file into `tests/worker/`, and drop `autotests` and `[[test]]`.
   - cli: move to `tests/cli/main.rs` with `emit`, `plan`, `session` and `tend` as modules.
   - In `.config/nextest.toml`, every `binary_id(...)` filter becomes `test(/^<module>::/)`.
   - Check: `cargo nextest list -P live` shows each case under its module.
2. **F2:**
   - Create `drivers/src/share.rs` (from `procedure.rs`, holding `ShareError` and `Plan`) and `share/{postgres,valkey,seaweedfs}.rs`.
   - Mirror it as `planner/src/share.rs` plus `share/{postgres,valkey,seaweedfs}.rs`, each with `Observed`, `planned`, and a `carried` in place of `created`.
   - Readers: `drivers/src/lib.rs`, `tests/src/{shares,users}.rs`, `live-tests` `database_share_holds_its_grants.rs` and `shares_of_valkey_and_seaweedfs.rs`.
3. **F3:**
   - Move planner `access`, `deadline`, `guest` and `probe` into `planner/src/docker/`, and rename drivers `docker/install.rs` to `docker/access.rs`.
   - Readers are the 33 files that `git grep -l 'planner::(deadline|guest|access)'` lists; the Rust compiler names each one left.
4. **F4:** move `Own`, `kept`, `OWN` and `own` into `planner/src/folder.rs`, using the spec's term "the engine's folder" (decision 205).
5. **F5:** apply calls `supervisor::placed(On::Here, false, Some(&(copy, exe)))` and plan calls `supervisor::same`. `current` and `copied` move into `supervisor.rs` as private functions.
6. **F6:** move the shared items to `main.rs` and rename `tend::tend` to `run`, with `main.rs:359` changed to match.
7. **F7:** each crate's one error goes in `error.rs`. Start with drivers by folding the ten into `DriverError`; the arm-by-arm `ExitCode` mapping in `cli/src/main.rs` shrinks with it.
8. **F11:** split `messages.rs` out of `decisions.rs` and re-export from `lib.rs` as before.

**Consumer sets and decisions**
- Consumer sets: {planner, drivers, cli, tests/src, live-tests} for F2–F7; {worker, its tests} for F11; {live-tests, nextest} for F1.
- New decisions needed: the executor's scope (F10), and the pin form (F8), with amendment text for decisions 223 and 413.

**What changed and why:** nothing; this is a read-only review. I tried and dropped two alternatives:
- Moving worker's message goldens to `tests/fixtures`: the crate is published, and an `include_str!` outside the crate breaks its packaged tests.
- Splitting `cli/resources.rs`: it has one job.

Breaks: none were asked for or run.

**Spec lines the code contradicts:**
- `ARCHITECTURE.md:387` says `drivers` holds "a folder each". Only `docker` is a folder.
- `ARCHITECTURE.md:138` says the store has "one interface" in two forms. `bucket` and `file` share no API.
- `ARCHITECTURE.md:535` and `:82`, as in F7 and F10.

**Unverified:**
- That `image_builds_without_session` passes over `drivers::docker::reached`. If it does, bollard's `http` and `pipe` features and `serde_urlencoded` leave live-tests. Settled by `cargo nextest run -P live -E 'test(/^image_builds_without_session::/)'` after F1.
- That no target needs its own feature set. Settled by `cargo check -p zirbana-live-tests --tests` after F1.
