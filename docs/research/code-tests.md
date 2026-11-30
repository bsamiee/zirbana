# [CODE_TESTS]

Inventory of the `tests` package at `HEAD` `02cb5cc` (WIP commit `3525f2a` holds the newest test edits): `tests/Cargo.toml`, the 52 files of `tests/src` (13,356 lines), the 177 files of `tests/fixtures`, and the 37 snapshots of `tests/src/snapshots` with their 13 pending `.snap.new`. Every line of every source file was read. Each test function was judged by the owner's criteria of 2026-11-29: kept only where it proves a real behavior against an oracle that is not the code restated, fails when that behavior breaks, and is the cheapest true form; deleted otherwise, and rebuilt only where rebuilding is the only way to keep a behavior that matters. No test is added. Hash literals named below as verified were recomputed outside the code (`shasum`, a Python reference of the length-prefixed digest).

Counts are per test function (an `rstest` with rows counts once): 399 functions over 1,102 `#[case]` rows.

| [VERDICT] | [FUNCTIONS] |
| :-------- | ----------: |
| Keep      |         334 |
| Rebuild   |          21 |
| Delete    |          44 |

The function count understates the owner's complaint: the bloat sits in rows and in harness repeated per file, not in functions without an oracle. Section 03 states where rows repeat one partition.

## [01]-[FILES]

| [INDEX] | [PATH]                     | [LINES] | [DOES]                                                                     | [DESIGN]            | [VERDICT] | [K/R/D] | [REASON]                                                                                              |
| :-----: | :------------------------- | ------: | :------------------------------------------------------------------------- | :------------------ | :-------- | :-----: | :---------------------------------------------------------------------------------------------------- |
|  [01]   | `tests/Cargo.toml`         |      55 | One package naming every engine crate but `drivers`                         | ARCH 06.2           | Rebuild   |    -    | Comment-bearing `cargo-shear` ignore and `[lib] doctest` comment; no `futures`, which `now_or_never` needs |
|  [02]   | `src/lib.rs`               |      48 | 46 `mod` lines under `#![cfg(test)]`                                       | ARCH 06.2           | Rebuild   |    -    | No dividers; no foundation module, so `docker.rs` and `document.rs` serve as one                      |
|  [03]   | `src/builders.rs`          |   1,823 | Generated builders through real `tsc`, `node`, `ty`, `python`             | 03.2, 03.3          | Keep      | 19/1/2  | Real compilers as oracle; one no-crash test, one duplicate of `resources.rs`                          |
|  [04]   | `src/bases.rs`             |     822 | Dockerfiles, closures of pnpm, uv, Cargo, .NET                             | 23.1 to 23.4        | Keep      | 12/0/1  | `cargo metadata` as reference oracle; one snapshot never recorded                                     |
|  [05]   | `src/docker.rs`            |     619 | Create bodies, config hash, plans, pulls, signers; also the shared helpers | 17.6 to 17.9        | Rebuild   | 17/3/2  | Two hash pins and two image pins restated; holds helpers 4 other files import                         |
|  [06]   | `src/commands/emit.rs`     |     681 | The engine's `emit` end to end over Node and Python                        | 03.4, 05.4          | Keep      | 23/0/2  | Application entry point; one runner-only case belongs to the packages                                 |
|  [07]   | `src/commands/session.rs`  |     455 | `session serve` and `attach` over real sockets                             | 20.5, 21.5          | Keep      |  9/1/0  | One case branches on a mode column and kills processes by command-line scan                            |
|  [08]   | `src/commands/exec.rs`     |     191 | `exec` status, signals, terminals, variables                               | 20.2                | Keep      | 10/0/0  | Real process behavior                                                                                 |
|  [09]   | `src/commands/tend.rs`     |     159 | `tend` over a home on macOS                                                | 19.6                | Keep      |  5/0/0  | Real folder effects                                                                                   |
|  [10]   | `src/commands/plan.rs`     |     126 | `plan` and `apply` refusals before any system                              | 26.2, 26.5          | Keep      |  4/0/0  | Whole stderr lines asserted                                                                           |
|  [11]   | `src/commands/unlock.rs`   |      67 | `unlock` parser and store refusals                                         | 22.4                | Keep      |  3/0/0  |                                                                                                       |
|  [12]   | `src/commands.rs`          |       8 | `mod` lines                                                                | -                   | Keep      |    -    |                                                                                                       |
|  [13]   | `src/resources.rs`         |     567 | App files read by Node, Python, `rustc`, `tsc`, `dotnet`                   | 05.4 to 05.6        | Keep      | 16/0/0  | Real runtimes as oracle                                                                               |
|  [14]   | `src/catalog.rs`           |     459 | Derived instances, limits, extensions, pins                                | 06.1 to 06.5, 07.3  | Rebuild   |  9/0/7  | Pin restatements, a test calling no catalog code, two model proptests restating the resolver         |
|  [15]   | `src/supervisor.rs`        |     427 | `launchctl`/`systemctl` answers, supervisor plans                          | 19.3, 19.4          | Keep      | 16/0/1  | Captured program output as oracle                                                                     |
|  [16]   | `src/shares.rs`            |     394 | PostgreSQL share steps, structure hash, bounds, pooler limits              | 07.5, 07.6, 07.4    | Keep      |  8/2/0  | Hashes verified; two `len && all` assertions                                                          |
|  [17]   | `src/metrics.rs`           |     362 | Crate-graph rules, source scan for I/O, line counts, metrics snapshot      | STANDARD 01 [23], 02| Delete    |  0/0/11 | Checks of the program's own structure, five of them tests of its own helpers                          |
|  [18]   | `src/store.rs`             |     355 | Record decode, secret drawing, loopback ports                              | 22.1, 22.5          | Keep      | 10/0/0  | Strong properties; free-port probe is a flaky form                                                    |
|  [19]   | `src/parts.rs`             |     346 | Part units into Docker bodies, proxy fronts, networks                      | 17.6, 15.4          | Rebuild   |  9/2/1  | One uploads-hash pin; one snapshot never recorded; Traefik flags restated                             |
|  [20]   | `src/resolver.rs`          |     316 | Fixture resolution, ports, two keep proptests                              | ARCH 02.1, 18.1     | Rebuild   |  4/0/4  | Proptests restate the defaults; two cases duplicate `keep.rs` and `apps.rs`                           |
|  [21]   | `src/tend.rs`              |     316 | Sweep, renewal, trim decisions                                             | 18.6, 19.6          | Keep      | 12/0/0  | Boundaries at 1 ns and 1 byte                                                                         |
|  [22]   | `src/registry.rs`          |     306 | Registry auth state machine, `DOCKER_AUTH_CONFIG`                          | 17.2, 22.6          | Keep      | 19/0/1  | One case tests `oci-spec`'s Docker Hub normalization                                                  |
|  [23]   | `src/environments.rs`      |     301 | Environment decode and rules                                               | 04.4, 14, 15.5      | Keep      |  9/0/1  | One case repeats `local.rs`'s rules in another scope                                                  |
|  [24]   | `src/local.rs`             |     296 | `local` decode, program grammar, keep refusals                             | 04.4, 18.1, 19.3    | Rebuild   |  5/2/0  | 85 refusal rows, many one partition per slot                                                          |
|  [25]   | `src/executor.rs`          |     283 | Stage order, bounds, failure by a model driver                             | ARCH 02.1           | Keep      |  4/0/0  | Model-based proptests                                                                                 |
|  [26]   | `src/placement.rs`         |     254 | Landing, placement refusals, forms                                         | 14.3, 14.4          | Keep      |  6/0/0  |                                                                                                       |
|  [27]   | `src/guest.rs`             |     224 | Lima file, guest size, edits, agent                                        | 17.4                | Keep      |  7/1/0  | Docker release `29.10.1` restated in rows                                                             |
|  [28]   | `src/plan.rs`              |     220 | Plan text and JSON, timer install, credentials                             | 26.2, 22.6          | Keep      |  6/0/0  | Snapshots of the product's own text                                                                   |
|  [29]   | `src/routes.rs`            |     220 | Routes, spread of copies, proxies                                          | 15.4, 15.5, 14.3    | Keep      |  4/1/0  | One `len && all` assertion                                                                            |
|  [30]   | `src/variables.rs`         |     194 | Connection values, OpenTelemetry variables                                 | 05.3, 13.5          | Keep      |  5/0/1  | One case compares two production tables                                                               |
|  [31]   | `src/members.rs`           |     186 | Catalog machine forms of each member                                       | 07.2, 07.4, 08, 09  | Rebuild   |  0/2/3  | Constants restated beside two real properties                                                         |
|  [32]   | `src/keep.rs`              |     183 | Supervisor refusals and keep defaults                                      | 18.1 to 18.3        | Keep      |  7/0/0  | Limits on both sides (999 us, 2^53 us)                                                                |
|  [33]   | `src/apps.rs`              |     172 | App decode and rules                                                       | 05, 10.2            | Keep      |  7/1/0  | One table repeats the NUL partition per field                                                         |
|  [34]   | `src/instances.rs`         |     167 | Instances, serves, majors, members                                         | 14.1, 14.2          | Keep      |  6/0/0  |                                                                                                       |
|  [35]   | `src/homes.rs`             |     161 | Queue and stream homes, name limits                                        | 10.2, 10.9          | Keep      |  3/0/0  | Limits on both sides (57, 63)                                                                         |
|  [36]   | `src/files.rs`             |     145 | Store file form: rename, mode, lock wait                                   | 22.2                | Keep      |  5/1/1  | Lock case decided by `thread::sleep`                                                                  |
|  [37]   | `src/deadline.rs`          |     143 | Traffic renewal of expiring containers                                     | 18.6                | Keep      |  4/0/2  | 16 KiB on both sides; two cases of serde and `Timestamp::MAX`                                         |
|  [38]   | `src/document.rs`          |     136 | Document decode; also the decode and assertion helpers                     | 02.1 to 02.5        | Keep      |  5/0/0  | `assert_refusals` uses the refused `len && all` form                                                  |
|  [39]   | `src/spellings.rs`         |     135 | Share spellings, S3 alias refusal                                          | 06.5                | Keep      |  3/0/1  | Properties; one duplicate of accumulation                                                             |
|  [40]   | `src/users.rs`             |     134 | Valkey ACL rules, SeaweedFS IAM actions                                    | 08.3, 09.3          | Keep      |  4/1/0  | Hash verified; one `len && all` assertion                                                             |
|  [41]   | `src/systemd.rs`           |     125 | Unit and timer text, systemd quoting                                       | 19.3                | Keep      |  5/0/0  | systemd's own quoting rules as oracle                                                                 |
|  [42]   | `src/secrets.rs`           |     117 | Secrets an environment wants                                               | 22.6                | Keep      |  1/0/0  |                                                                                                       |
|  [43]   | `src/launchd.rs`           |     114 | Property lists, reload and removal waits                                   | 19.3                | Keep      |  4/0/0  |                                                                                                       |
|  [44]   | `src/access.rs`            |     102 | Docker install steps, `sg` re-run quoting                                  | 16.2, 16.3          | Keep      |  4/1/1  | `/bin/sh` as quoting oracle; release restated                                                         |
|  [45]   | `src/work.rs`              |     102 | Work schema steps                                                          | 10.3                | Keep      |  3/0/0  |                                                                                                       |
|  [46]   | `src/session.rs`           |      87 | Session counts, due and idle times                                         | 20.5                | Keep      |  5/0/0  | Label hash verified; 1 ns limits                                                                      |
|  [47]   | `src/probe.rs`             |      80 | Health checks and helper gates                                             | 18.4                | Keep      |  3/1/0  | Helper case pastes the production shell loop                                                          |
|  [48]   | `src/identity.rs`          |      63 | Reserved names, variable names, folders, probe text                        | 02.2, 02.3          | Keep      |  6/0/0  |                                                                                                       |
|  [49]   | `src/bucket.rs`            |      58 | Object keys of the bucket form, lock holder                                | 22.3, 22.4          | Keep      |  2/1/0  | Message checked by a loop of `contains`                                                               |
|  [50]   | `src/folder.rs`            |      49 | Every path of the engine folder                                            | 19.1                | Delete    |  0/0/2  | 44 rows restating one `match`                                                                         |
|  [51]   | `src/vendors.rs`           |      46 | Vendor slot refusals                                                       | 04.7                | Keep      |  3/0/0  |                                                                                                       |
|  [52]   | `src/proxy.rs`             |      23 | Proxy routers file                                                         | 15.4                | Keep      |  2/0/0  | Snapshot never recorded                                                                               |
|  [53]   | `src/machine.rs`           |      17 | Machine baseline steps                                                     | 16.3                | Keep      |  1/0/0  |                                                                                                       |
|  [54]   | `fixtures/definitions/`    |  72 files | One definition per language beside the `document.json` each prints     | ARCH 04.1, 03.4     | Keep      |    -    | The fixture contract; read by `emit.rs` and 8 files by `include_str!`                                 |
|  [55]   | `fixtures/resources/`      | 102 files | Generated app files of 25 apps, written and checked stale by `xtask`   | 05.4                | Rebuild   |    -    | 25 C# and 24 Rust files are compiled by nothing                                                       |
|  [56]   | `fixtures/bases/`, `store/`|   5 files | Captured `dotnet` and `uv` outputs, store record and lock              | 23.2, 22.2          | Keep      |    -    | Program output as captured oracle                                                                     |
|  [57]   | `src/snapshots/`           | 37 + 13 new | `insta` snapshots                                                     | STANDARD 01 [22]    | Rebuild   |    -    | 13 pending, 3 referenced and missing, `metrics` a ratchet                                             |

## [02]-[FINDINGS]

### [02.1]-[SNAPSHOTS]

Pending `.snap.new`, each read against its accepted `.snap`:

| [INDEX] | [SNAPSHOT]                     | [CHANGE]                                                                                      | [VERDICT] |
| :-----: | :----------------------------- | :-------------------------------------------------------------------------------------------- | :-------- |
|  [01]   | `launchd-user-defaults`        | `<key>ZirbanaLogsMaxFiles</key><integer>5</integer>` added                                    | Intended  |
|  [02]   | `launchd-user-every-field`     | Same key added                                                                                | Intended  |
|  [03]   | `launchd-system-as-a-user`     | Same key added                                                                                | Intended  |
|  [04]   | `launchd-timer-user`           | Max-files key added; `/engine/1.4.2/` becomes `/engine/<version>/`                            | Intended  |
|  [05]   | `launchd-timer-system`         | Same two changes                                                                              | Intended  |
|  [06]   | `systemd-unit-defaults`        | `LogsMaxFiles=5` added under `[X-Zirbana]`                                                     | Intended  |
|  [07]   | `systemd-unit-every-field`     | Same line added                                                                               | Intended  |
|  [08]   | `systemd-unit-manual`          | Same line added                                                                               | Intended  |
|  [09]   | `systemd-timer-user`           | `/engine/1.4.2/` becomes `/engine/<version>/`                                                 | Intended  |
|  [10]   | `systemd-timer-system`         | Same                                                                                          | Intended  |
|  [11]   | `plan-placed`                  | `instance traefik` becomes `instance reverse-proxy` on `box` and `web`                         | Intended  |
|  [12]   | `plan-placed-json`             | `"name": "traefik"` becomes `"name": "reverse-proxy"` twice                                    | Intended  |
|  [13]   | `metrics`                  | Counts of 13 members move (codegen functions 86 to 173, catalog variants 60 to 134, and more)  | Pin, no oracle |

- No regression is among them; the max-files key is read back by trim at `crates/planner/src/tend.rs:166` and written at `crates/planner/src/supervisor/launchd.rs:167` and `systemd.rs:110`
- The accepted timer snapshots held `/engine/1.4.2/` while the workspace version is `0.0.0` (`Cargo.toml:9`), so they failed before the WIP change; the `.replace` at `tests/src/launchd.rs:46` and `systemd.rs:71,122` is the fix
- Three referenced snapshots exist neither accepted nor pending, so `cargo insta test --check` fails on them and no run of the suite followed their tests (inferred from no `.snap.new`):
  - `proxy-buckets` at `tests/src/proxy.rs:12`
  - `proxy-fronts` at `tests/src/parts.rs:186`
  - `bases-python-virtual` at `tests/src/bases.rs:384`
- `metrics` records whatever the tree held: no person can read 222 changed counts against an input, and every commit churns it (STANDARD 01 [23] requires accepting it in the causing commit)
- No row of `tests/src/tend.rs` states a max-files other than the default 5: every `rotated` is `4` (`tend.rs:57`), so the new key's read path at `crates/planner/src/tend.rs:149` meets only its default

### [02.2]-[FOUNDATION]

Helpers repeated per file, which one shared module replaces:
- 23 files each declare an `enum Failure` of `#[from]` wrappers (`access.rs` excepted), many holding the same five variants (`Refusal`, `DocumentError`, `PlanError`, `serde_path_to_error::Error`, `jiff::Error`)
- `tests/src/docker.rs:37-147` exports `Failure`, `PIN`, `IMAGE`, `DIGEST`, `PROJECT`, `BRIDGE`, `tools`, `platform`, `labels`, `logs`, `row`, `search`, `holding`, `owned` to `parts.rs:19`, `probe.rs:12`, `proxy.rs:4`, a file of Docker cases serving as the foundation
- `tests/src/document.rs:11-40` exports `decode`, `checked`, `assert_refusals`, `assert_refused_at`, `directory`, `thing` to 17 files
- JSON document builders `document`/`app`/`backend`/`production` are written 7, 5, 4, and 3 times (`apps.rs:10`, `homes.rs:26`, `instances.rs:30`, `placement.rs:74`, `spellings.rs:29`, `catalog.rs:18`, `routes.rs:43`, `environments.rs:12`, `vendors.rs:6`)
- Owner builders `of`/`private`/`owner` in `homes.rs:35`, `catalog.rs:46`, `spellings.rs:33`, `shares.rs:55`
- Process builders `engine`/`folder`/`listed` in `commands/emit.rs:55-87`, `commands/exec.rs:17-35`, `commands/plan.rs:25`, `commands/unlock.rs:20`, `commands/session.rs:89`, `commands/tend.rs:27-33`, `files.rs:43`
- Machine fixtures `ONE`/`TWO` in `instances.rs:26`, `placement.rs:17-19`, `routes.rs:55`
- Refusal sorting by rendered text in `keep.rs:51-56`, `resolver.rs:51`, `supervisor.rs:206`, the form STANDARD 01 refuses ("Value rendered to text and then compared")
- Docker's release `29.10.1` is spelled in `access.rs:41-48`, 11 times in `guest.rs`, and in `plan.rs:157`, where `zirbana_planner::docker::access::RELEASE` (read by `machine.rs:2`) states it
- The curl helper pin is restated whole at `docker.rs:37` and its digest at `docker.rs:322`, `parts.rs:260`, `parts.rs:281`; the registry pin at `docker.rs:485`; every `cargo xtask bump` breaks these tests with no fault in the code
- `assert_refusals` (`document.rs:22-27`) compares by `len() == len() && all(contains)` inside `assert!`, the form `rust:testing` 03 refuses as passing `[A, A]` against `[A, B]`; the same form at `routes.rs:217`, `shares.rs:178`, `shares.rs:300`, `users.rs:67`

### [02.3]-[PER_FILE]

`tests/src/builders.rs`:
- `:16-155` the runner embeds a Node script and a Python script as string constants and parses compiler output by `split_once` on markers (`:134-139`); `ty` takes `--output-format json` where `concise` is parsed by hand (inferred from `ty` 0.0.x flags), `tsc` holds no JSON output
- `:1193` `relational_database_reads_each_property...` tests the hand-written TypeScript kernel's reader, whose refusal text `resources.rs:229` already asserts for both languages: delete
- `:1316` the `proptest!` block's one property counts `*/` per module; keep the property, as `#[property_test]` (PLAN 02.1 fault: the census counts none)
- `:1792` `reference_beside_its_default_reads_as_the_shape_it_names` asserts only `Ok`: delete
- Each of 11 two-language functions starts `node` and `tsc`, or `uv` and `ty`, per row: the costliest pure test of the package, and the cheapest true form, since no other oracle says a generated builder type-checks

`tests/src/bases.rs`:
- `:25`, `:196`, `:200`, `:203`, `:389-390` image pins restated as inputs; snapshots of the Dockerfile embed them, so a pin bump moves no snapshot (inputs, not oracles)
- `:47-59` polls the closure once with `Waker::noop()`, which is `futures::FutureExt::now_or_never` (`futures` is a ledger crate, STANDARD 03 [23])
- `:292` `tagged` splits an image reference on `:`, `-`, `@` by hand, where `oci_spec::distribution::Reference` (already a dependency) parses it
- `:63-79` `uv` and `sdk` answer by `contains` on joined command text
- `:449` the rebuild hash `0473a9ab…` verified as SHA-256 of the JCS text in its message
- `:570` `cargo_closure_...` is the strongest test of the file: `cargo metadata` as reference, then the closure loaded alone with `--locked`
- `:734` `base_folder_outside_the_repository...` checks only the error path `node.folder`, a blind negative, and the `Folder` rule PLAN 02.1 owes has no table: delete
- `:756` `assert!(older_node < newest_node && …)` hides which side broke

`tests/src/docker.rs`:
- `:152-153` config-hash literals `f58408f8…` and `02e3bb21…` pasted from a run: rebuild the bare-body case to compare the body without that label, the hash held by the relation cases at `:250`
- `:250` 32 rows of `config_hash(set) == config_hash(bare)` as a bool; the in-place set is exactly `ContainerUpdateBody`'s fields in `bollard-stubs`, a reference the rows restate by hand (inferred cheaper form: rows derived from that type's serialized keys)
- `:258` `config_hash_refuses_an_integer_a_double_cannot_hold` is `serde_jcs`'s refusal of 2^53+1, a dependency fact (PLAN 02.1 names JCS rows): delete
- `:442` `deadline_past_the_last_instant_fails` reaches only at `Timestamp::MAX`, which no container meets: delete
- `:477` `assert_eq!((a == b, c == d, e != f), (true, true, true))` prints no value: rebuild
- `:575-582` `Debug` searched for the credential's text, the one honest form of "prints no secret"

`tests/src/commands/emit.rs`:
- `:387` `runner_run_by_hand_ends_naming_what_it_lacks` runs the package runners with no engine; it belongs to `pytest` and the JavaScript package's own suite: delete
- `:514` `argument_past_the_command_exits_usage_naming_it` repeats the usage partition `commands/plan.rs:122` holds: delete
- `:136` asserts Node's own warning code `[MODULE_TYPELESS_PACKAGE_JSON]`, a dependency's text
- `:211` reads `packages/javascript/zirbana/dist/definition.js`, which only `gate:tsc` builds, while `gate:insta` depends on `gate:fetch` alone (`.config/mise.toml:136-139`): an ordering defect of the gate

`tests/src/commands/session.rs`:
- `:334-354` `attach_starts_serve_and_reads_its_one_line` picks its expected tuple by `if refused` (a mode column turned into a branch) and kills every process whose command line holds the home path, found by scanning all processes with `sysinfo`: rebuild into its two outcomes with the spawned `serve` held as a child
- `:221` the macOS case serves a Docker answer by hand-parsed HTTP in a thread; its `WouldBlock` read is deterministic only because the thread starts after it (read)

`tests/src/catalog.rs`:
- `:94` `request_yields_the_variable_of_each_property...` proves each category's vocabulary through collision refusals, which `variables.rs:57` states directly: delete
- `:131` `request_is_identified_by_its_owner` calls no catalog or resolver code (PLAN 02.1): delete
- `:142` and `:151` restate pins, repositories, and majors; `:153-159` checks digest shape alone, so the wrong `BUILT` digests PLAN 02.1 records pass: delete both
- `:315` `every_refusal_of_every_request_is_reported_at_once` is the fourth test of accumulation (`apps.rs:104`, `resolver.rs:206`, `spellings.rs:127`): delete
- `:394-458` both proptests rebuild the placement rule in the test (`placed` at `:369`, limit table at `:445`), a second implementation sharing its author; the explicit limit rows at `:241` and `:299` hold the partitions: delete both

`tests/src/members.rs`:
- `:84` `each_form_starts_its_units...` asserts nine facts, of which the secret-draw (`:113-117`) and secret-free `Debug` (`:118-119`) are behavior and the ports, volumes, stops, and flags are catalog constants restated: rebuild to the two properties
- `:124` `pgbouncer_runs_as_postgres...` keeps one behavior, the quote doubling of the auth file (`:145`) and the include written last (`:149`); its `ROWS` restate the ini: rebuild
- `:154` `traefik_reads_its_dynamic_folder...` restates flags: delete
- `:168` `category_served_inside...` restates a table entry: delete
- `:180` `image_reference_yields_the_digest...` tests `zirbana_catalog::digest`, a hand parse of what `oci_spec::distribution::Reference::digest` returns: delete with the production function
- `:29` the ACL hash `836958c3…` verified as SHA-256 of the password

`tests/src/metrics.rs`:
- No section divider in the file, against CLAUDE 05
- `:183` the direction rule is what `deny.toml`'s rows name (ARCH 06.3: "`deny.toml` names which crate may name which"), so cargo-deny holds it; its I/O list `:166-169` lacks `flate2` and `tracing` (PLAN 02.1)
- `:211` the source scan for clocks and files is a lint over this repository's own code, Rasm's dylint library being its home (STANDARD 01 [07])
- `:236`, `:250` features and build scripts are manifest checks (`no_member_holds_a_build_script` is cargo-deny's `[bans.build]`, inferred)
- `:231`, `:262`, `:297`, `:312`, `:319`, `:339` test the file's own helpers: delete
- `:349` the metrics snapshot is a ratchet whose oracle is the previous run; the owner set it as gate row [23], so its move to a gate task outside `tests` is an owner ruling
- `MetricsError::Parse` (`:81`) is unread by any case (PLAN 02.1)

`tests/src/folder.rs`:
- `:29` 22 rows times two homes and `:46` 4 rows restate the one `match` of `zirbana_planner::folder::kept`, failing only when a path is changed on purpose: delete both

`tests/src/resolver.rs`:
- `:169` `daemon_is_kept_by_launchd_on_a_mac_and_by_systemd_on_linux` repeats `keep.rs:136`'s notify row: delete
- `:206` accumulation repeated: delete
- `:226-315` both proptests compute the expected keep from the same defaults the resolver holds (`unstated` at `:232-251`, `Restart::OnFailure` at `:307`), and `keep.rs:94-126` holds those defaults as rows: delete both

`tests/src/local.rs`:
- `:177` 59 rows and `:206` 26 rows of decode refusals checked by path alone; the `as_a_tagged_word` partition repeats in 9 rows across slots, NUL in 9, `as_a_list` in 5 (`:120`, `:127`, `:138`, `:180`, `:198`): rebuild each table to one row per partition (inferred about 35 rows of 85)
- `:238` the program grammar's 29 refusals and `:248` its 5 acceptances hold POSIX limits on both sides (255 and 256 bytes, 1023 and 1024): keep

`tests/src/apps.rs`:
- `:40-63` 19 rows by path alone, NUL repeated at `:56`, `:58`, `:61`: rebuild to distinct partitions

`tests/src/environments.rs`:
- `:262` `containers_and_daemons_breaking_their_rules_are_refused_each` is `local.rs:266`'s case under `environment:production`: delete

`tests/src/deadline.rs`:
- `:51` `deadline_file_reads_as...` decodes a two-field derive: delete
- `:104` reaches `Timestamp::MAX`: delete
- `:119` the 5 percent property is DESIGN 18.6's sentence as a predicate: keep, as `#[property_test]`

`tests/src/files.rs`:
- `:106-120` the lock case decides order by `thread::sleep(500 ms)` inside the update on a current-thread runtime; whether the spawned reader contends at all depends on where `updated` yields (inferred), the flaky and unreached forms of `rust:testing` 04: rebuild over a barrier
- `:123` `a_file_is_written_at_its_mode...` repeats `:46`'s mode check for another mode: delete

`tests/src/parts.rs`:
- `:138` uploads hash `1a4cad76…` pasted: rebuild to the relation the config-hash label already takes at `:90-93`
- `:182-184` restates Traefik's flags; keep the `proxy-fronts` snapshot, drop the flags: rebuild
- `:227` `part_containers_take_the_names...` repeats `:206`'s long-name refusal and `:142`'s names: delete

`tests/src/probe.rs`:
- `:18-27` `looped` pastes the production shell loop, so `:75` is tautological; its one behavior is rounding up (1500 ms to 2, 59 s 1 ns to 60): rebuild to that

`tests/src/registry.rs`:
- `:45-54` `a_reference_s_registry_is_the_host_it_names` holds `oci-spec`'s normalization (STANDARD 03 finding): delete

`tests/src/variables.rs`:
- `:37` `each_connection_gives_every_property...` compares `outputs` with `interface`, two production tables: delete; `:57` holds the same lists as literals
- `:60-127` five independent cases share one `for` loop: rows of the next rebuild

`tests/src/spellings.rs`:
- `:106-108` filters inputs by `.prop_filter`, which PLAN 02.1 refuses beside a strategy built to the rule
- `:127` accumulation repeated: delete

`tests/src/supervisor.rs`:
- `:414` `tend_sits_in_its_supervisor_folder_named_for_its_engine_folder` pins three hash-suffixed names (`785167436a92`, `44fc6530d01d`, `43e915c1557a`) that `executor.rs:31-33` and the timer snapshots also hold: delete

`tests/src/store.rs`:
- `:233-243` `unheld` binds port 0, drops the listener, and hands the port on, the "port probed free" form; three cases rest on it (`:246`, `:266`, `:285`)
- `:181-193` two cases in one `for` loop

`tests/src/access.rs`:
- `:41-48` release `29.10.1` restated: rebuild to `RELEASE`
- `:98` `a_docker_group_id_that_is_no_number...` asserts `ParseIntError` propagation: delete

`tests/src/bucket.rs`:
- `:54-56` a `for` loop of `assert!(refusal.contains(..))`: rebuild to one `assert_eq!` of the message users read

`tests/src/guest.rs`:
- `:103-157` the Docker release restated in every listing and edit: rebuild to `RELEASE`

`tests/src/routes.rs`, `shares.rs`, `users.rs`:
- `routes.rs:217`, `shares.rs:178`, `shares.rs:300`, `users.rs:67`: `len && all` inside `assert!`: rebuild to set equality

`tests/fixtures/resources/`:
- `xtask/src/lib.rs:112-117` writes four files per app of each definition case; `tsc --build tests/fixtures` and `ty`/`pyright` type the TypeScript and Python ones; the 25 C# `Zirbana.g.cs` files and the 24 Rust `backend/mod.rs` files other than `portfolio`'s (compiled by `resources.rs:566`) are checked by no compiler, only for staleness: generator output pinned with no oracle (PLAN 02.1 already owes their naming)

Form and layout:
- `apps.rs`, `catalog.rs`, `document.rs`, `lib.rs`, `local.rs`, `machine.rs`, `metrics.rs`, `proxy.rs`, `vendors.rs` hold no full section divider (CLAUDE 05)
- `executor.rs:53-56` files `Step` under `[ERRORS]`; `bases.rs:299` and `variables.rs:34` invent a `[TESTS]` section
- Seven `proptest!` blocks (`builders.rs:1316`, `catalog.rs:394`, `deadline.rs:119`, `executor.rs:236`, `resolver.rs:226`, `spellings.rs:51,101`, `store.rs:308`) where PLAN 02.1 asks `#[property_test]`

## [03]-[ROWS]

Rows repeating one partition, the bulk the owner named:

| [INDEX] | [TABLE]                                     | [ROWS] | [REPEATED_PARTITION]                                                   |
| :-----: | :------------------------------------------ | -----: | :--------------------------------------------------------------------- |
|  [01]   | `local.rs:177` refused field                |     59 | Tagged word per slot, NUL per slot, list per record                    |
|  [02]   | `local.rs:206` refused keep field           |     26 | Tagged word per field                                                  |
|  [03]   | `keep.rs:74` container refusals             | 13 x 2 | Every row run on both systems, where Docker's answer is one            |
|  [04]   | `docker.rs:218` in-place settings           |     32 | One row per `HostConfig` field, derivable from `ContainerUpdateBody`   |
|  [05]   | `environments.rs:65` refused shape          |     21 | Window rows of one validator                                           |
|  [06]   | `apps.rs:40` refused app field              |     19 | NUL per field                                                          |
|  [07]   | `folder.rs:29` engine paths                 | 22 x 2 | Every row of one `match`                                               |
|  [08]   | `builders.rs:1364` misplaced field          |     21 | Distinct faults, kept                                                  |

## [04]-[SPLIT]

Facts on `tests` beside `live-tests`, for the reader of the peers' layouts:
- Selection is by package and nextest's `default-filter` (`.config/nextest.toml:7`): every case of `tests` runs in the gate, `live-tests` runs under `-P live` save its `here::` cases
- ARCH 06.2 states the gate's `here::` cases "reach nothing outside their process"; `tests` holds no such line, and many of its cases do reach outside:
  - The built engine binary through the artifact edge `CARGO_BIN_FILE_ZIRBANA_CLI_zirbana`: all of `commands/` (57 functions)
  - `node`, `tsc` of `node_modules`, the built `packages/javascript/zirbana/dist`: `builders.rs`, `resources.rs`, `commands/emit.rs`
  - `uv`, `ty`, `.venv/bin/python`, `python3`: `builders.rs`, `resources.rs:163`, `commands/emit.rs:67`
  - `rustc` (`resources.rs:386`), `dotnet new` and `dotnet build` (`resources.rs:403-410`), `cargo metadata` (`bases.rs:600`, `metrics.rs:185`), `/bin/sh` (`access.rs:73`)
  - Real loopback TCP binds (`store.rs:233-291`), Unix sockets and ptys (`commands/session.rs`, `commands/exec.rs`), file locks and renames (`files.rs`)
  - macOS-only cases by `#[cfg(target_os = "macos")]`: all of `commands/tend.rs:1`, `commands/session.rs:219`
- Every other file of `tests/src` (about 280 functions) is pure: decode, resolve, plan, and judge over values, with no process, socket, or file
- `gate:insta` depends on `gate:fetch` alone (`.config/mise.toml:136-139`), not on `gate:pnpm`, `gate:tsc`, or a `uv sync`, though the cases above need them
- No `tests` case needs Docker, a machine, or a vendor; those are `live-tests`' alone
- Slow-timeout overrides already single out `commands::emit::` and `commands::session::` (`.config/nextest.toml:12-18`), the cases that start processes

## [05]-[PEERS]

- `docs/research/peers-*.md` hold no section on test layout; the other reader covers it, and section 04 states this scope's facts
- `peers-engine.md` 01.3 (`:94`): Aspire and Pulumi hold a live process, "so a declaration is no data a document holds and no fixture compares"; `tests/fixtures/definitions` with `commands/emit.rs:118` is the one test form that design buys, and it stays
- `peers-work.md` 01 (`:9`): Homebrew's `service do` renders one declaration into both launchd and systemd; `launchd.rs` and `systemd.rs` snapshot one daemon row through both writers, the same contract
- `peers-network.md` 03.5 (`:154`): Pebble serves ACME in tests, a real fake beside the engine, the form `commands/session.rs:221`'s hand-written Docker HTTP answer lacks (inferred: a recorded Docker answer served by a crate in the ledger, `hyper`, in place of a hand parser)

## [06]-[GAPS]

What DESIGN or PLAN 02.1 promises and no kept case holds, recorded, not added:
- A stated max-files other than 5 reaching trim (`crates/planner/src/tend.rs:166`)
- The schema `pattern` of `Name`, `Domain`, `Id`, `ZoneId` against each validator (PLAN 02.1)
- `zirbana_types::Folder`'s own rule of kept and refused relative paths (PLAN 02.1; `identity.rs:35-46` holds two joins and one non-UTF-8 refusal)
- A tagged kind inside a union among the fixtures (PLAN 02.1)
- `tend --system` (PLAN 02.1)
- Of PLAN 02.1's resolver rows: `local` backend `forms` naming R2 twice (`placement.rs:200` holds the backend's own `forms` twice, refused `By::Twice`, which may be that row), and two apps' `bucket('images')` making one share with `lock: true` (`apps.rs:84` holds the refusal side alone)
- The `BUILT` digests of the PostgreSQL pin, wrong today (PLAN 02.1), which the only test touching them checks for shape (`catalog.rs:153`)

## [07]-[JUDGMENT]

The scope is a sound base to cut in place, not to rewrite. Most functions hold a real oracle: hand-written expected values from DESIGN's rules, captured `launchctl`, `systemctl`, `dotnet`, and `uv` output, real compilers and runtimes, `cargo metadata`, `/bin/sh`, and hashes that recompute outside the code (six verified). Coverage chasing shows as width, not as empty tests:
- 85 decode rows of `local.rs` and more in `apps.rs`, `environments.rs`, `keep.rs`, `docker.rs` repeat one partition per slot
- Accumulation of refusals is tested four times, launchd's notify refusal twice, keep defaults twice by rows and by proptests that restate them
- `metrics.rs` and `folder.rs` check the program's own structure and mapping
- Pins and hashes pasted from runs fail on every `cargo xtask bump` with no fault in the code

Two defects stop the gate today: three snapshots referenced and never recorded, and `gate:insta` running cases that need the built JavaScript package and Python environment without depending on them. The harness is the weakest part: 23 `Failure` enums, builders of documents and processes written per file, a Docker case file serving as the shared module, and a refused assertion form in the one shared refusal helper. After the 44 deletions, 21 rebuilds, the row cuts of section 03, and one foundation module, the package holds about 330 functions and, by the row estimates (inferred), about 750 rows.
