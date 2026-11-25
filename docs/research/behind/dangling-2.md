Waiting on the scratch verification run (`cargo dylint --all-targets`, `cargo shear`, and the unused-feature check) to finish before writing the report.
Waiting for the scratch check (`cargo dylint --all-targets`, `cargo shear`, `cargo deny check bans`, and the unused-feature build check) to complete.
The scratch verification (`cargo dylint --all-targets`, `cargo shear`, `cargo deny check bans`, and the unused-feature build check) is actively compiling; waiting for it to finish.
Waiting for `cargo dylint -- --tests --keep-going` in the scratch export to finish so row `[153]` is settled completely before writing the report.
`cargo dylint -- --tests --keep-going` is checking the last two packages (`zirbana-cli` and `zirbana-live-tests`); waiting for it to finish.
BASE: fcb727a

## Standing `docs/research/behind/` findings

`docs/research/behind/dangling.md` (read at `eb5b547`) is not repeated below. Status of its rows at `fcb727a`:

- **Landed since `eb5b547`**: `1.03` (engine copy half only), `1.04`–`1.10`, `1.12`, `2.01`–`2.08`, `2.10`, `2.12` (most), `2.13`, `3.01`–`3.04`, `3.06` (`BodyExt::frame` half), `4.01`, `5.02`–`5.03`, `5.08`, `5.10`, `6.01`–`6.03`, `6.05`, `7.01`, `7.04`, `9.02`, `9.05` (`awaited` timeout), `9.06`, `9.09`–`9.10`, `9.14`–`9.16`, `10.03` (`lima`/`sweep` groups), `11.02`, `11.09`, `11.11`, `12.04`, `13.03`, `13.05` (`sysinfo` memory half).
- **Recorded in `docs/DESIGN.md` or `docs/STANDARD.md` section 08**: `1.02` (`[176]`, `[161]`), `5.01` (`[111]`/`[273]`), `7.02` (`[442]`), `7.03` (`[96]`/`[535]`), `10.01` (`[171]`), `10.04` (`[156]`), `11.01` (`[470]`, `[189]`), `14.07` (`[177]`), `14.09` (`[156]`).
- **Settled or escalated here**: `10.02`, `10.05`, `10.06` (`F7`); `13.05` (`F9`); `14.08` (`F11`).
- **Still stand unlanded and unrecorded**: `1.01`, `1.03` remainder (`binary: file(...)` upload and Linux user lingering `[251]`), `1.11`, `2.09`, `2.11`, `2.14`, `3.05`, `3.06` remainder (xattr receipt), `5.04`–`5.07`, `5.09`, `5.11`–`5.16` (`5.11`/`8.03` overlap `behind/structure.md` F3), `6.04`, `8.01`–`8.02`, `9.01`, `9.03`, `9.04` remainder, `9.07`–`9.08`, `9.11`–`9.13`, `9.17`–`9.18`, `11.03`–`11.08`, `11.10`, `12.01`–`12.03`, `12.05`–`12.06`, `13.01`–`13.02`, `13.04`, `14.01`–`14.06`.
- **Other unlanded `docs/research/behind/` reports** (beyond `STANDARD.md` row `[175]`'s older list): `decisions-to-write.md` (`F1`), `structure.md`, `guidance-and-repository.md`, `mutation-store.md`, `tests-xtask-metrics-session.md`, `docker.md`, `supervisors.md`, `crates-and-language.md`, `foundation.md`.

## Ranked findings

### `F1` (`fault`) — `docs/research/behind/decisions-to-write.md:7-8,22-76`, `docs/DESIGN.md:1439-1767`

Twenty-five drafted or amended decisions from five landed slices (`[08]-[PARTS]` through `[12]-[IMAGE]`) sit unwritten in `decisions-to-write.md` while `docs/DESIGN.md` stops at `[536]`, leaving twenty `DESIGN.md` rows contradicting landed code (`[208]`, `[209]`, `[236]`, `[252]`, `[256]`, `[265]`, `[397]`, `[440]`, `[443]`, `[456]`, `[482]`, `[485]`, `[487]`, `[488]`, `[494]`, `[516]`, `[517]`, `[518]`, `[520]`, `[522]`), and the remaining bullet at `:7-8` (`Instance.keep` default pass) already landed (`crates/document/src/environment.rs:154` is `Option<Keep>`, `crates/resolver/src/parts.rs:105` unwraps on `None`).

Change: Number the six new decisions of sections `[08]`–`[12]` as `[537]`–`[542]` in `docs/DESIGN.md`, apply all nineteen amendments listed in `decisions-to-write.md:26-75` to the existing rows (`[208]`, `[209]`, `[236]`, `[252]`, `[256]`, `[265]`, `[397]`, `[440]`, `[443]`, `[456]`, `[482]`, `[485]`, `[487]`, `[488]`, `[494]`, `[516]`, `[517]`, `[518]`, `[520]`, `[522]`), update `research/phase-06-plan.md` gaps `[04.1][05,07,17]` and `[04.3][17]` and `research/definition-run.md` line 170, and delete `docs/research/behind/decisions-to-write.md`.

### `F2` (`tooling`) — `mise.toml:29`, eleven library `Cargo.toml` files, `crates/worker/src/decisions.rs:163,173`

Running `cargo dylint --all --workspace --fail-on-no-libraries -- --tests --keep-going` in a clean scratch export of `fcb727a` produced zero errors in every integration test (`zirbana-tests`, `crates/cli/tests`, `crates/codegen/tests`, `crates/worker/tests`, `xtask/tests`, and all twenty `live-tests` binaries) and exactly eight `single_reader` errors, all caused by empty `(lib test)` harnesses on library crates missing `[lib] test = false` (`crates/store/src/file.rs:32`, `crates/catalog/src/lib.rs:82,111`, `crates/document/src/document.rs:83`, `crates/planner/src/docker.rs:135,247`, `crates/planner/src/supervisor.rs:97`, `crates/drivers/src/supervisor.rs:107`), while `crates/worker/src/decisions.rs:163,173` keeps two dead `#[cfg_attr(all(test, dylint_lib = "rasm_lints"), expect(single_reader, ...))]` attributes even though `crates/worker/Cargo.toml:9` already sets `[lib] test = false`.

Change:
1. Add `[lib]\ntest = false` (matching `crates/worker/Cargo.toml:8-9`) to the eleven library manifests with no inline unit tests: `crates/{catalog,codegen,document,drivers,executor,planner,providers,resolver,store,types}/Cargo.toml` and `xtask/Cargo.toml`.
2. Delete lines `163` and `173` (`#[cfg_attr(all(test, dylint_lib = "rasm_lints"), expect(single_reader, ...))]`) from `crates/worker/src/decisions.rs`.
3. In `mise.toml:29`, change `"cargo dylint --all --workspace --fail-on-no-libraries -- --all-features",` to `"cargo dylint --all --workspace --fail-on-no-libraries -- --all-targets",`.
4. Close `docs/STANDARD.md` row `[153]` (`tests/src/plan.rs:27` `fn wanted` no longer exists) and trim the `single_reader` clause from row `[113]`.

### `F3` (`fault`) — `crates/planner/src/session.rs:36`, `crates/cli/src/commands/session.rs:253`, `docs/DESIGN.md:1477,1765`

Decision `[534]` (amending `[246]`) requires a session label to hash `<pid>:<start>:<pgid>` using `rustix::process::getpgrp()`, yet `crates/planner/src/session.rs:36` (`pub fn label(pid: u32, start: u64) -> String`) and `crates/cli/src/commands/session.rs:253` still hash `<pid>:<start>` with no open row in `docs/STANDARD.md` section 08.

Change:
```rust
// crates/planner/src/session.rs:34-36
/// The SHA-256 in lowercase hex of `<pid>:<start>:<pgid>`, a test runner's process id, its start in whole seconds since the epoch, and the process group of `attach` (decisions 246 and 534).
#[must_use]
pub fn label(pid: u32, start: u64, pgid: u32) -> String { hex::encode(Sha256::digest(format!("{pid}:{start}:{pgid}"))) }
```
In `crates/cli/src/commands/session.rs:253`, pass `rustix::process::getpgrp().as_raw_nonzero().get().cast_unsigned()` as the third argument (and update callers in `tests/src/session.rs` and `crates/cli/tests/session.rs`).

### `F4` (`fault`) — `crates/worker/src/decisions.rs:22-35`, `crates/worker/src/memory.rs:61,152`, `docs/DESIGN.md:1766`, `docs/STANDARD.md:178-179`

Decision `[535]` (amending `[96]` and `[119]`) specifies JSON `Open` (`source`, `timeout`, `retry: { attempts, cap, dead }`) and `Shutdown` (`{ grace }`) messages that `Memory::new` and `Memory::shutdown` accept in place of `Duration`s, yet `Retry` (`crates/worker/src/decisions.rs:24-29`) lacks `dead`, no `Open`/`Shutdown` message types exist, `Memory::new` and `Memory::shutdown` (`crates/worker/src/memory.rs:61,152`) still take `Duration`, and `docs/STANDARD.md:178-179` marks `[W1]` and the memory store of `[W2]` landed with no section 08 row.

Change: Add `Open` (`source: Source`, `timeout: Option<Duration>`, `retry: Retry` with `dead: Option<Duration>` parsed via decision `[119]`'s duration decoder and defaulted per `[96]`) and `Shutdown { grace: Duration }` deserializable messages to `crates/worker/src/decisions.rs`, update `Memory::new(open: Open)` and `Memory::shutdown(&mut self, shutdown: Shutdown, now: Timestamp)` in `crates/worker/src/memory.rs` with their tests in `crates/worker/tests/` and `tests/src/worker.rs`, or record an explicit phase `[W2]` row in `docs/STANDARD.md` section 08 if deferred to the next worker pass.

### `F5` (`fault`) — `crates/document/src/environment.rs:160-169`, `crates/resolver/src/parts.rs:133-138`, `docs/DESIGN.md:361,1715`

Amended decision `[484]` (`docs/DESIGN.md:1715`) and `crates/catalog/src/lib.rs:73` give `kv()` its own `Category::KeyValue` instance, yet `Part` (`crates/document/src/environment.rs:160-169`) omits `Kv`, `crates/resolver/src/parts.rs:133-138` maps only `Postgres`/`Bucket`/`Cache`/`Stream`, and prose at `docs/DESIGN.md:361` still reads *"whose share sits on the stream instance (decision [484])"*.

Change: Add `Kv` to `Part` in `crates/document/src/environment.rs:166`, add `Part::Kv => Category::KeyValue,` in `crates/resolver/src/parts.rs:137`, regenerate `zirbana.schema.json` and TypeScript/Python builders via `cargo xtask generate`, add a golden/resolver test for `instance(kv, ...)`, and rewrite `docs/DESIGN.md:361` to *"Kept key-value data (sessions, locks, idempotency keys) is a request of its own, `kv()`, on a derived instance of its own (decision [484]), since a server holds one eviction policy and a stream filling its memory must not refuse session or lock writes"*.

### `F6` (`fault`) — `crates/catalog/src/lib.rs:107`, `crates/resolver/src/parts.rs:7,207`, `docs/DESIGN.md:1674`

`crates/catalog/src/postgres.extensions` (55 creatable extensions landed with trial `[12]`) has no reader: `crates/catalog/src/lib.rs:107` still exports `pub const UNINSTALLABLE: [&str; 3] = ["timescaledb", "pg_search", "pg_cron"];` and `crates/resolver/src/parts.rs:207` still filters `UNINSTALLABLE.contains(...)`, letting uncreatable names such as `postgis-3` or typos pass planning silently against decision `[443]`.

Change:
```rust
// crates/catalog/src/lib.rs (replacing lines 104-107)
/// Whether `extension` is among the extensions the member's PostgreSQL image creates (DESIGN 06.6 and decision 443).
#[must_use]
pub fn creatable(extension: &str) -> bool { include_str!("postgres.extensions").lines().any(|line| line == extension) }
```
In `crates/resolver/src/parts.rs:7,207`, import `creatable` in place of `UNINSTALLABLE` and filter `!creatable(extension)` (updating `tests/src/resolver.rs` if any fixture requests an extension outside `postgres.extensions`).

### `F7` (`tooling`) — `Cargo.toml:42,63,73`, `crates/types/Cargo.toml:10`, `mise.toml:28-30`

Verified in registry source (`nutype_macros-0.8.0/src/common/parse/derive_trait.rs`, `bytesize-2.7.0/src/parse.rs`) and by a scratch `cargo check --workspace --all-targets` (`exit=0`) and `cargo shear` (`exit=0`): `nutype`'s `"serde"` feature and `bytesize`'s `"std"` feature have zero readers, `derive_more`'s `"from_str"` feature is read only by `crates/types`, and no workspace crate declares any feature so `--all-features` in `mise.toml:28,30` is a no-op (settling `dangling.md` `10.02`, `10.05`, `10.06` and `STANDARD.md` row `[156]`).

Change:
- `Cargo.toml:42`: `derive_more = { version = "2.1.1", default-features = false, features = ["display"] }`
- `crates/types/Cargo.toml:10`: `derive_more = { workspace = true, features = ["as_ref", "from_str"] }`
- `Cargo.toml:63`: `nutype = { version = "0.8.0", default-features = false, features = ["derive_unchecked"] }`
- `Cargo.toml:73`: `bytesize = { version = "2.7.0", default-features = false }`
- `mise.toml:28,30`: drop `--all-features`, and add `"cargo shear",` after `cargo deny check`.

### `F8` (`tooling`) — `deny.toml:27-38`, `mise.toml:31`, `.claude/tools/check.sh:48`

Running `cargo deny check bans` without `-A unused-wrapper` in scratch at `fcb727a` exits `0` with seventeen `unused-wrapper` warnings (`deny.toml:27` `zirbana-codegen`/`zirbana-executor`/`xtask`; `:28` `zirbana-cli`/`xtask`; `:29` `zirbana-cli`/`zirbana-resolver`/`xtask`; `:34` `zirbana-cli`/`zirbana-drivers`; `:36` `zirbana-cli`/`zirbana-tests`; `:37` `zirbana-worker-c`/`zirbana-worker-napi`/`zirbana-worker-py`/`zirbana-tests`; `:38` `xtask`), forcing `-A unused-wrapper` to silence real wrapper typos, while `:37` still lacks `zirbana-live-tests` (row `[171]`).

Change: Trim the seventeen absent wrappers from `deny.toml:27-38` (deleting `:38`, since `xtask` is its own sole wrapper and no crate depends on it; add future worker-binding crates and `zirbana-live-tests` in the commit that creates or links each), and drop `-A unused-wrapper` from `mise.toml:31` and `.claude/tools/check.sh:48`.

### `F9` (`fault`) — `docs/STANDARD.md:65,66,78,93,94,95,97,98,101,108`

Ten section 03 crate-ledger rows contradict the member `Cargo.toml` manifests at `fcb727a`: `[05]` omits `live-tests`; `[06]` says `fs-err` and `ignore` are "in tests" while `cli`, `drivers`, `store`, `live-tests`, and `xtask` all name `fs-err` (`tokio` feature in `cli`, `drivers`, `live-tests`) and `xtask` names `ignore`; `[18]` cites nonexistent `signal` in `cli` and `stream::select_all` (zero hits in source) while omitting `io-std` in `drivers`, `tokio` (`rt`) in `store`, and `futures` (`alloc`) in `executor`/`cli`; `[33]` omits `store`, `tests`, `live-tests`, `xtask` for `tempfile`; `[34]` and `[37]` omit `drivers` and `store` (`sha2`) and `drivers` (`hex`); `[35]` omits `hyper-util`'s `client-legacy`/`http1` features in `drivers`; `[38]` omits `cli` and `live-tests` for `rustix`; `[41]` omits `cli` (`try_lock` in session); `[48]` claims `secrecy` is in `catalog` and `store` "with no feature", whereas `planner`, `tests`, and `live-tests` also name it and `store` enables `features = ["serde"]`.

Change: Update the ten rows in `docs/STANDARD.md` section 03 (exact replacement lines in the closing section below).

### `F10` (`reduction`) — `docs/STANDARD.md:171,189,191,193,194,218,220-222,229-230,233,237,242`

Nine section 08 open rows and five section 06 lines carry settled or contradicted status: `[176]` (`:230`) still says *"The slice of what `tend` owes"* after `tend` landed without it; `[161]` (`:220`) still says readiness waits on `[488]` (landed) and *"The rebuild of the binary's commands"* (landed); `[155]` (`:218`) still waits for `plan` and `apply` to commit (landed); `[164]` (`:221`) says `wanted` is 82 lines (now 50) and says `planned` drops a foreign holder with no id (fixed at `crates/planner/src/docker.rs:285-291`); `[165]` (`:222`) says `resolver::Keep` and a 471-line `crates/resolver/src/lib.rs` remain (both landed); `[182]` (`:233`) was superseded by `docs/research/work-model.md`; `[193]` (`:242`) still waits on `queue-model.md` and `work-tools.md` (replaced by `work-model.md` and `observation.md`) and still lists inter-app addresses (decided by `[533]`); `[186]` (`:237`) sits out of numeric order after `[188]` and falsely claims `[164]` and the first fault of `[176]` landed; `[175]` (`:229`) omits `decisions-to-write.md`, `structure.md`, and `guidance-and-repository.md`; section 06 (`:171,189,191,193,194`) still names `Colima`.

Change: Replace `Colima` with `Lima` in `docs/STANDARD.md:171,189,191,193,194` and close/update the nine section 08 rows (exact text below).

### `F11` (`fault`) — `live-tests/tests/engine_binary_arrives.rs:414`, `docs/ARCHITECTURE.md:622`, `.config/nextest.toml:32`, `docs/BRIEF.md:116,146`, `tests/src/docker.rs:530`, ten test files

The sole non-helper `#[ignore]` attribute in the repository (`live-tests/tests/engine_binary_arrives.rs:414`: `#[ignore = "x64 needs Colima's Rosetta, since .NET fails under QEMU"]`) skips the Linux `x64` trial after Lima replaced Colima and decision `[516]` disabled Rosetta, directly contradicting `docs/ARCHITECTURE.md:622` (trial `[01]`: *"arrived through each with no install script on a Mac and on Linux arm64 and x64 on 2026-11-24"*); stale Colima references also remain at `.config/nextest.toml:32`, `tests/src/docker.rs:530`, and `docs/BRIEF.md:116,146` (beyond the two comments noted in row `[195]`), and ten test files still cite vanished section 08 row numbers (`[21]` in `tests/src/docker.rs:336`; `[39]` in `tests/src/local.rs:148`; `[52]` in `live-tests/tests/image_builds_without_session.rs:1`; `[121]` in `tests/src/placement.rs:161,265`; `[143]` in `live-tests/tests/systemd_limits_hold.rs:3` and `tests/src/supervisor.rs:402,405`; `[159]` in `crates/cli/tests/session.rs:4,259,290` and `live-tests/tests/session_outlives_its_caller.rs:6,230`; `[160]` in `live-tests/tests/local_runs_unchanged.rs:11`, `live-tests/tests/systemd_keeps_a_unit.rs:1,230`, and `live-tests/tests/systemd_keeps_a_unit/{apt,dnf}.Dockerfile:1`).

Change:
- Update `live-tests/tests/engine_binary_arrives.rs:414` to `#[ignore = "x64 needs a native linux/amd64 host; decision 516 leaves Rosetta and QEMU off in the Lima guest"]` and amend `docs/ARCHITECTURE.md:622` to state that `x64` ran on Colima before `[516]` and now requires a native `x64` runner (tracking it in row `[116]`).
- Replace `Colima` with `Lima` in `.config/nextest.toml:32`, `tests/src/docker.rs:530`, and `docs/BRIEF.md:116,146`.
- Replace closed row citations `[21]`, `[39]`, `[52]`, `[121]`, `[143]`, `[159]`, `[160]` in those ten test files with the corresponding `DESIGN.md` decision numbers (`[214]`, `[383]`, `[482]`, `[384]`, `[430]`/`[431]`, `[247]`/`[437]`).

### `F12` (`depth`) — `crates/document/src/app.rs:94-113`, `docs/DESIGN.md:1764`, `docs/STANDARD.md:170`

Decision `[533]` specifies an inter-app process reference under `needs` yielding `HOST` and `PORT`, yet `Request` (`crates/document/src/app.rs:94-113`) holds no process-reference variant and `docs/STANDARD.md:170` (phase `[04]` `[FRONT]` owed list) omits `[533]`, leaving it unscheduled in any phase.

Change: Append `and an app's needs referencing another app's process for HOST and PORT (decision [533])` to `docs/STANDARD.md:170` (phase `[04]` owed list), and add the `Process(Id<Process>)` variant to `Request` (`crates/document/src/app.rs:94-113`) in that phase `[04]` slice.

### `F13` (`reduction`) — `docs/DESIGN.md:1524`, ten `docs/research/*.md` files

Twenty-two `Unverified:` claims across `docs/DESIGN.md` and ten research files have been settled by landed runs and decisions, leaving stale doubt in the corpus:
- `docs/DESIGN.md:1524` (`[293]`) and `docs/research/parts.md:630` (`declare const process` with `@types/node` settled by `accessors-typescript.md`); `parts.md:632` (Colima loopback superseded by Lima `[256]`).
- `docs/research/image-distribution.md:219-223`, `docs/research/phase-06-plan.md:470,484,485`, `docs/research/build-input.md:707` (settled by `member_image_reaches_one_digest.rs` and `decisions-to-write.md:69-74`).
- `docs/research/phase-06-plan.md:478` (SigV4 signer settled as `rusty-s3` 0.12.0 in `STANDARD.md` row `[24]`/`[169]`).
- `docs/research/lima-alone.md:211,212` (amd64 exec format error and `host.docker.internal` reaching `127.0.0.1` settled in `decisions-to-write.md:49,51`).
- `docs/research/one-machine.md:412,419,420` (`object_store`, `age`, and `russh` `ring` bans settled by `plan-07-{bucket,ssh}.md` and `STANDARD.md` rows `[23]`–`[25]`).
- `docs/research/worker-contract.md:520,521` (SQL on PG 19 and `jiff-sqlx` source settled by `queue-store.md` and decision `[532]`).
- `docs/research/postgres-19.md:431,435` (PgBouncer 1.26.1 and PostGIS 3.7.0 on 19.0 settled by `queue-store.md:221` and `postgres_image_holds_its_extensions.rs`).
- `docs/research/resolver.md:603-608` (PGDG 19 packages, pgmq/pgschema/PgBouncer, SeaweedFS `weed server -s3`, S3 IAM, Valkey ACL prefixes settled by `postgres-19.md`, `queue-store.md`, `phase-06-plan.md`).
- `docs/research/builder-review.md:171,188,189,191` (engine sizes, user-manager cgroup delegation, mode `0600` launchd plists, maturin sdist settled by `engine_binary_arrives.rs`, `systemd_limits_hold.rs`, `supervisor_carries_out_a_plan.rs`, and `STANDARD.md` `[89]`).

Change: Strike or mark settled each of those twenty-two bullets with its settling file or decision, and remove the *"is unverified"* clause from `docs/DESIGN.md:1524`.

### `F14` (`structure`) — `docs/ARCHITECTURE.md:7,52,459-493,624,633,639-641`

`docs/ARCHITECTURE.md` contradicts landed code in three places: section 06.3 (`:464-485`) omits the real edges `planner --> document` and `drivers --> document` (both present in `deny.toml:30` and member manifests) while drawing nonexistent `executor --> types` (`:478`) and `drivers --> store` (`:482`); section 09 omits run dates/results for landed trials `[03]` (`:624`), `[12]` (`:633`), `[18]` (`:639`), `[19]` (`:640`), and `[20]` (`:641`); and `:7,:52` still say a definition *"prints one document"* where decision `[517]` writes `document.json` into `ZIRBANA_OUTDIR`.

Change: In `docs/ARCHITECTURE.md`: update `:7,:52` to *"writes one document"*; in `:464-493` add `planner --> document` and `drivers --> document` and delete `executor --> types` and `drivers --> store`; in `:624,633,639-641` append each landed `live-tests` case and date (`session_outlives_its_caller.rs`, `postgres_image_holds_its_extensions.rs`, `lima_alone_runs_docker.rs`, `supervisor_carries_out_a_plan.rs`, `systemd_limits_hold.rs`, all 2026-11-24).

### Refusals

- **`refused` — nine `#[ignore]` helpers in `live-tests/tests/{docker_installs_on_linux,store_keeps_a_record,systemd_keeps_a_unit}.rs`**: each is an inner subprocess or container entry point invoked by `-- --ignored --exact` from its parent test, not a skipped test.
- **`refused` — `crates/worker/src/decisions.rs:31` `expect(manual_default_field_values)`**: required because `zirbana-worker` builds on stable Rust (decision `[504]`, tracked in `STANDARD.md` row `[166]`).
- **`refused` — `docs/research/behind/open-rows-7.md` item `[new-8]` omitted from `docs/DESIGN.md`**: superseded by `docs/research/work-model.md`.
- **`refused` — six Colima comments in `live-tests` tests of the developer's active Docker context**: those refer to the host's pre-existing Colima installation observed during live runs, not Zirbana's guest.

## Findings grouped by consumer set

- **Group A — Engine catalog, document, resolver, codegen (`F5`, `F6`, `F12` code)**: touches `crates/catalog`, `crates/document`, `crates/resolver`, generated `zirbana.schema.json`, TypeScript/Python builders, and `tests/src/{resolver,placement}`.
- **Group B — Planner & CLI session (`F3`)**: touches `crates/planner`, `crates/cli`, `tests/src/session.rs`, `crates/cli/tests/session.rs`.
- **Group C — Worker core (`F4`)**: touches `crates/worker`, `crates/worker/tests`, `tests/src/worker.rs` (isolated from engine crates).
- **Group D — Workspace tooling, manifests, bans, lints (`F2`, `F7`, `F8`)**: touches `Cargo.toml`, eleven library `Cargo.toml` files, `crates/types/Cargo.toml`, `crates/worker/src/decisions.rs`, `deny.toml`, `mise.toml`, `.claude/tools/check.sh`.
- **Group E — Specs, research corpus, and test comments (`F1`, `F9`, `F10`, `F11`, `F12` row, `F13`, `F14`)**: touches `docs/{DESIGN,STANDARD,ARCHITECTURE,BRIEF}.md`, `docs/research/*.md`, `.config/nextest.toml`, and test comments/ignore reason (no production code rebuild).

## Closing

### What changed and why

No repository file was changed (read-only audit at `fcb727a`). Scratch exports in `$SCRATCH/agents/investigate-dangling/` were used to verify `cargo dylint -- --tests --keep-going`, `cargo shear`, `cargo deny check bans`, and feature trimming via `cargo check --workspace --all-targets`, then removed.

### Breaks before and after

None (read-only investigation).

### Decisions amended

- `docs/DESIGN.md`: write all twenty-five rows of `docs/research/behind/decisions-to-write.md` (`[08]`–`[12]`) as `[537]`–`[542]` and amendments to `[208]`, `[209]`, `[236]`, `[252]`, `[256]`, `[265]`, `[397]`, `[440]`, `[443]`, `[456]`, `[482]`, `[485]`, `[487]`, `[488]`, `[494]`, `[516]`, `[517]`, `[518]`, `[520]`, `[522]` (`F1`); rewrite `docs/DESIGN.md:361` to match amended `[484]` (`F5`); strike the *"is unverified"* phrase at `docs/DESIGN.md:1524` (`[293]`, `F13`).

### `docs/STANDARD.md` rows closed or changed

Section 03 ledger replacements (`F9`):
- `[05]`: `In use in tests and live-tests, and in the binary from phase 6, which finds a Rust app's binary root (decision [347])`
- `[06]`: `In use: fs-err 3.3.2 (tokio in cli, drivers, live-tests; sync in store, tests, xtask), and ignore 0.4.35 in tests and xtask`
- `[18]`: `In use: tokio 1.54.1 (fs, io-std, io-util, net, process, rt, time in drivers; io-std, io-util, macros, net, process, rt, sync, time in cli; rt in store; macros, rt in tests; all in live-tests), futures 0.3.34 (alloc in cli and executor; no feature in drivers and live-tests), and tokio-util 0.7.20 at codec in cli`
- `[33]`: keep body, begin `In use in cli, drivers, store, tests, live-tests, and xtask: tempfile 3.27.0 with no feature...`
- `[34]`: `In use in catalog, planner, drivers, and store: 0.11.1 with no feature`
- `[35]`: append `with client-legacy and http1 on hyper-util in drivers`
- `[37]`: `In use in catalog, planner, drivers, and store: 0.4.3 at alloc, in bollard's tree`
- `[38]`: `In use in drivers, cli, and live-tests: 1.1.6 at std and process...`
- `[41]`: `In use in store and cli: fs_err::File::lock...`
- `[48]`: `In use in catalog, planner, store (with serde), tests, and live-tests: 0.10.3...`

Section 08 open rows closed or changed (`F2`, `F7`, `F8`, `F10`, `F11`, `F12`):
- **Close `[153]`**: `cargo dylint -- --all-targets` passes with zero errors once `[lib] test = false` lands (`F2`).
- **Close `[155]`**: `plan` and `apply` landed; move the next binary-size reading into `[116]`.
- **Close `[182]`**: superseded by `docs/research/work-model.md`.
- **Update `[113]`**: `Four tagged decoders stay written by hand, since serde's derived unit variant also reads {"<word>": null}, which rows refuse` (`ANSWERED_AT`: `Serde`).
- **Update `[116]`**: add `re-measure engine and package sizes after plan/apply added aws-lc-sys, and re-run Linux x64 on a native amd64 host after decision [516] turned Rosetta off`.
- **Update `[156]`**: drop the three gate changes once `F7` lands; keep the generator/emit/pnpm items.
- **Update `[161]`**: drop the settled `[488]` wait and the *"rebuild of the binary's commands"* column; retain the hidden `probe` command for `ExecStartPost=`, deleted macOS system job, launchd override leak, host without systemd, and `changed` > 60 lines (`ANSWERED_AT`: `The deepen of row [195]`).
- **Update `[164]`**: drop `wanted` 82 lines and `planned` `let id = id?` (both fixed); keep `docker_answers_at_the_named_version` image cleanup, `attach`/`served` > 60 lines, `-v`/`-q` across `sg`, create-warning live case, and the three uncaught breaks.
- **Update `[165]`**: keep only the proxied-zone TLS challenge trial (`ANSWERED_AT`: `Phase [07], before hosted DNS proxying`).
- **Update `[171]`**: close once `F8` removes unused wrappers; `zirbana-live-tests` enters `deny.toml:37` in the commit that adds `zirbana-worker` to `live-tests/Cargo.toml`.
- **Update `[175]`**: add `structure.md` and `guidance-and-repository.md` (and delete `decisions-to-write.md` once `F1` lands).
- **Update `[176]`**: change `ANSWERED_AT` from `The slice of what tend owes, test-first` to `The deepen of row [195], test-first`.
- **Update `[186]`**: re-place in numeric order or delete once `[195]` owns the remaining phase `[05]` deepen; remove the false claims that `[164]` and the first fault of `[176]` landed.
- **Update `[193]`**: drop inter-app addresses (decided by `[533]`) and change `ANSWERED_AT` to `A plan of the phases after [07], building on research/work-model.md and research/observation.md`.

### Spec lines contradicted by code

- `docs/DESIGN.md:361` (`kv()` on stream instance vs `crates/catalog/src/lib.rs:73` own `Category::KeyValue`)
- `docs/DESIGN.md:1439,1440,1467,1483,1487,1496,1628,1671,1674,1687,1713,1716,1718,1719,1725,1747,1748,1749,1751,1753` (20 unamended rows vs landed slices in `decisions-to-write.md`)
- `docs/DESIGN.md:1477,1765` (`[246]`/`[534]` `<pid>:<start>:<pgid>` vs `crates/planner/src/session.rs:36`)
- `docs/DESIGN.md:1715` (`[484]` `kv()` instance vs missing `Part::Kv` in `crates/document/src/environment.rs:160-169`)
- `docs/DESIGN.md:1764` (`[533]` inter-app process `needs` vs `crates/document/src/app.rs:94-113`)
- `docs/DESIGN.md:1766` (`[535]` `Open`/`Shutdown` JSON messages vs `crates/worker/src/memory.rs:61,152`)
- `docs/ARCHITECTURE.md:7,52,464-485,622,624,633,639-641`
- `docs/BRIEF.md:116,146`
- `docs/STANDARD.md:65,66,78,93,94,95,97,98,101,108,170,171,189,191,193,194,218,220-222,229-230,233,237,242`

### Unverified

- `Unverified:` whether `cargo nextest run --workspace` and `cargo clippy --workspace --all-targets` pass after landing `F2` (`[lib] test = false`) and `F7` (feature trims), settled by `mise run gate` in a check worktree applying Group D.
- `Unverified:` whether `tests/src/resolver.rs` contains any fixture naming an extension absent from `crates/catalog/src/postgres.extensions` when `F6` lands, settled by `cargo nextest run -p zirbana-tests -E 'test(resolver)'` after applying `F6`.
- `Unverified:` whether `live-tests/tests/engine_binary_arrives.rs` case `x64` still passes on a native `linux/amd64` host after `plan`/`apply` added `aws-lc-sys`, settled by `cargo nextest run -p zirbana-live-tests --test engine_binary_arrives -- --ignored` on a `linux/amd64` runner.

