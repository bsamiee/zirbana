# [CODE_LIVE]

Inventory of `live-tests` at `HEAD` `02cb5cc`: its manifest, 45 Rust files, and 3 fixture trees, 11,040 lines read whole on 2026-11-29. It judges each of the 177 test functions against the owner's criteria of 2026-11-29: a test stays only where it proves a real behavior by a real oracle, fails when that behavior breaks, and is the cheapest true form; every other test goes, and a test is rebuilt only where rebuilding is the one way to keep a behavior that matters. No new test enters. Shared helpers form one foundation. Line numbers are those of `HEAD`. Inferences are marked inferred.

Citations take these forms:
- `file.rs:line` cites `live-tests/tests/file.rs`, and `here/x.rs` cites `live-tests/tests/here/x.rs`
- `ARCH`, `DESIGN`, `PLAN`, `STANDARD` cite the files of `docs`, and `nextest.toml` cites `.config/nextest.toml`

## [01]-[COUNTS]

| [INDEX] | [VERDICT] | [TEST_FUNCTIONS] | [SHARE] |
| :-----: | :-------- | ---------------: | ------: |
|  [01]   | Keep      |              119 |     67% |
|  [02]   | Rebuild   |               35 |     20% |
|  [03]   | Delete    |               23 |     13% |
|  [04]   | Whole     |              177 |    100% |

Functions count once whatever their `#[case]` rows; rows that go inside a kept function are named in section 04. Kept bodies move into the one binary of section 07 and read the one foundation, which is a rebuild of the harness and not of the test.

## [02]-[FILES]

| [INDEX] | [PATH]                                     | [LINES] | [DESIGN]         | [VERDICT] |
| :-----: | :----------------------------------------- | ------: | :--------------- | :-------- |
|  [01]   | `Cargo.toml`                               |      92 | ARCH 06.2        | Rebuild   |
|  [02]   | `live.rs`                                  |      34 | ARCH 06.2        | Rebuild   |
|  [03]   | `support.rs`                               |     200 | None             | Rebuild   |
|  [04]   | `here.rs`                                  |     272 | 17.2, 17.4       | Rebuild   |
|  [05]   | `here/answered.rs`                         |     172 | 18.4             | Rebuild   |
|  [06]   | `here/unmanaged.rs`                        |      85 | 19.3             | Keep      |
|  [07]   | `docker_answers_at_the_named_version.rs`   |      57 | 17.2             | Rebuild   |
|  [08]   | `docker_installs_on_linux.rs`              |      77 | 17.3             | Keep      |
|  [09]   | `signed_pull_reaches_the_daemon.rs`        |      93 | 17.6, 22.6       | Keep      |
|  [10]   | `ssh_holds_a_bare_machine.rs`              |     112 | 16.2             | Keep      |
|  [11]   | `registry_reaches_a_machine.rs`            |     135 | 23.7             | Rebuild   |
|  [12]   | `local_runs_unchanged.rs`                  |     138 | 20.1             | Delete    |
|  [13]   | `plan_reads_the_secret_store.rs`           |     142 | 22.6, 26.5       | Keep      |
|  [14]   | `traffic_renews_a_deadline.rs`             |     148 | 18.6             | Keep      |
|  [15]   | `ssh_reaches_docker_on_a_machine.rs`       |     167 | 16.2, 17.5       | Rebuild   |
|  [16]   | `launchd_keeps_a_job.rs`                   |     168 | 18.2, 19.6       | Rebuild   |
|  [17]   | `postgres_image_holds_its_extensions.rs`   |     168 | 07.3, 07.7       | Rebuild   |
|  [18]   | `image_builds_over_grpc.rs`                |     174 | 23.5             | Rebuild   |
|  [19]   | `up_serves_an_app.rs`                      |     177 | 20.1, 20.2       | Rebuild   |
|  [20]   | `ready_holds_until_the_probe_passes.rs`    |     182 | 18.4             | Rebuild   |
|  [21]   | `registry_read_answers_a_pull.rs`          |     185 | 17.6             | Rebuild   |
|  [22]   | `supervisor_carries_out_a_plan.rs`         |     196 | 19.3, 19.4       | Keep      |
|  [23]   | `guest_starts_under_its_home.rs`           |     204 | 17.4             | Rebuild   |
|  [24]   | `bucket_lock_refuses_a_second_holder.rs`   |     212 | 22.4             | Delete    |
|  [25]   | `session_outlives_its_caller.rs`           |     226 | 20.5             | Rebuild   |
|  [26]   | `floor_keeps_pace_with_a_held_snapshot.rs` |     248 | 10.6             | Delete    |
|  [27]   | `plan_sees_a_hand_change.rs`               |     256 | 17.7, 17.8       | Keep      |
|  [28]   | `tend_sweeps_this_computer.rs`             |     266 | 19.6             | Rebuild   |
|  [29]   | `queue_share_sends_once.rs`                |     278 | 10.3, 10.5       | Rebuild   |
|  [30]   | `parts_start_under_up.rs`                  |     296 | 14.1, 20.3       | Rebuild   |
|  [31]   | `store_locks_a_unit.rs`                    |     310 | 22.3, 22.4       | Keep      |
|  [32]   | `apply_brings_docker_to_local.rs`          |     313 | 17.8, 17.9       | Keep      |
|  [33]   | `baseline_converges.rs`                    |     320 | 16.3, 19.6       | Rebuild   |
|  [34]   | `member_image_reaches_one_digest.rs`       |     344 | 07.7             | Rebuild   |
|  [35]   | `fixture_gives_each_test_a_database.rs`    |     360 | 21.1 to 21.5     | Keep      |
|  [36]   | `database_share_holds_its_grants.rs`       |     388 | 07.5             | Rebuild   |
|  [37]   | `shares_of_valkey_and_seaweedfs.rs`        |     391 | 08.3, 09.3       | Keep      |
|  [38]   | `engine_binary_arrives.rs`                 |     403 | ARCH 04.3        | Rebuild   |
|  [39]   | `lima_alone_runs_docker.rs`                |     421 | 17.4             | Rebuild   |
|  [40]   | `systemd_keeps_a_unit.rs`                  |     462 | 18.2, 19.3, 19.6 | Rebuild   |
|  [41]   | `snapshot_equals_git.rs`                   |     643 | 23.2, 23.3       | Rebuild   |
|  [42]   | `postgres_store_keeps_its_work.rs`         |     883 | 10, 11           | Rebuild   |
|  [43]   | `bases_build_an_app.rs`                    |     291 | 23.1, 23.2       | Rebuild   |
|  [44]   | `bases_build_an_app/` (34 files)           |     289 | 23.1             | Keep      |
|  [45]   | `engine_binary_arrives/` (12 files)        |     148 | ARCH 04.3        | Rebuild   |
|  [46]   | `systemd_keeps_a_unit/` (2 files)          |      21 | 18.2             | Keep      |

What each file does:

| [INDEX] | [PATH]                                     | [DOES]                                                                           |
| :-----: | :----------------------------------------- | :------------------------------------------------------------------------------- |
|  [01]   | `Cargo.toml`                               | Package with `autotests = false`, ten `[[test]]` targets, 40 dev-dependencies    |
|  [02]   | `live.rs`                                  | Binary `live`: 30 `mod` lines, 3 nightly features                                |
|  [03]   | `support.rs`                               | Socket of the Docker context, a home, dind relay, daemon rows, polls, builds     |
|  [04]   | `here.rs`                                  | Transport against a fake socket, guest observation by a stand-in `limactl`       |
|  [05]   | `here/answered.rs`                         | Daemon readiness probes over loopback and processes                              |
|  [06]   | `here/unmanaged.rs`                        | `PATH` search by scope, files written and removed with no manager                |
|  [07]   | `docker_answers_at_the_named_version.rs`   | Older daemon refuses API 1.53; a wait outlasts the client timeout                |
|  [08]   | `docker_installs_on_linux.rs`              | Fresh Ubuntu guest installs Docker by the pinned script and reruns under `sg`    |
|  [09]   | `signed_pull_reaches_the_daemon.rs`        | Private ghcr image pulled by a signed route, a refused token                     |
|  [10]   | `ssh_holds_a_bare_machine.rs`              | Exit before stdin, absent Docker, remote forward, held port                      |
|  [11]   | `registry_reaches_a_machine.rs`            | Image built here pulled by digest on a machine through the tunnel                |
|  [12]   | `local_runs_unchanged.rs`                  | CLI `plan`, `apply`, `apply` on this Mac                                         |
|  [13]   | `plan_reads_the_secret_store.rs`           | Named plan reads Doppler, six refusals by exit code                              |
|  [14]   | `traffic_renews_a_deadline.rs`             | Byte counters past 16 KiB renew an expiring container                            |
|  [15]   | `ssh_reaches_docker_on_a_machine.rs`       | Host key refusal, exec streams, file write, Tailscale policy, `dial-stdio`       |
|  [16]   | `launchd_keeps_a_job.rs`                   | Property lists in each domain, `KeepAlive` on failure, the timer's self-removal  |
|  [17]   | `postgres_image_holds_its_extensions.rs`   | Image offers exactly the catalog's extensions, each created, PgBouncer reach     |
|  [18]   | `image_builds_over_grpc.rs`                | `Control.Solve` reproducibility, base pre-pull, machine build, refusals          |
|  [19]   | `up_serves_an_app.rs`                      | CLI `up` and `exec`: every part reached, removed after the hold closes           |
|  [20]   | `ready_holds_until_the_probe_passes.rs`    | Container readiness gates, 15 rows                                               |
|  [21]   | `registry_read_answers_a_pull.rs`          | Anonymous, unauthorized, and signed reads against Docker's own read              |
|  [22]   | `supervisor_carries_out_a_plan.rs`         | Driver loads, reloads, uploads, and removes launchd jobs                         |
|  [23]   | `guest_starts_under_its_home.rs`           | Lima fetch receipts; guest made, resized, stopped, started                       |
|  [24]   | `bucket_lock_refuses_a_second_holder.rs`   | R2 and B2 answers to conditional writes                                          |
|  [25]   | `session_outlives_its_caller.rs`           | Session process removes a killed caller's objects; `tend` after a killed session |
|  [26]   | `floor_keeps_pace_with_a_held_snapshot.rs` | 2,000 sends a second through a held snapshot on a remote machine, 320 s          |
|  [27]   | `plan_sees_a_hand_change.rs`               | Hand changes by the `docker` CLI read by the planner                             |
|  [28]   | `tend_sweeps_this_computer.rs`             | One sweep: deadlines, snapshots, logs, copies                                    |
|  [29]   | `queue_share_sends_once.rs`                | Outbox, movers, sender roles, a stream log in one share                          |
|  [30]   | `parts_start_under_up.rs`                  | Parts started twice keep their ports and data                                    |
|  [31]   | `store_locks_a_unit.rs`                    | Store on R2: lock race, sealing, unlock; refusal on B2                           |
|  [32]   | `apply_brings_docker_to_local.rs`          | Create, recreate, update, remove; readiness failure; digest moved; slow stop     |
|  [33]   | `baseline_converges.rs`                    | Bare stand-in to baseline, timer, daemons, sweep; owned machine install          |
|  [34]   | `member_image_reaches_one_digest.rs`       | PostgreSQL image built to its pin, fallback, index in 2 registries               |
|  [35]   | `fixture_gives_each_test_a_database.rs`    | `session attach` fixtures: template copies, `own`, TypeScript scope              |
|  [36]   | `database_share_holds_its_grants.rs`       | Database shares' roles, grants, bounds, retire, a failed folder                  |
|  [37]   | `shares_of_valkey_and_seaweedfs.rs`        | Valkey users and SeaweedFS identities made, retired, enabled                     |
|  [38]   | `engine_binary_arrives.rs`                 | `npm`, `pnpm`, `uv`, NuGet install and start the engine on macOS and Linux       |
|  [39]   | `lima_alone_runs_docker.rs`                | Lima's resize, lock, agent kills, socket path length                             |
|  [40]   | `systemd_keeps_a_unit.rs`                  | Ten cases inside six distributions' systemd containers                           |
|  [41]   | `snapshot_equals_git.rs`                   | Snapshot trees against `git write-tree`, refusals, `git daemon` ports            |
|  [42]   | `postgres_store_keeps_its_work.rs`         | Worker's PostgreSQL store: moves, leases, steps, streams, retention              |
|  [43]   | `bases_build_an_app.rs`                    | Closures read in a container, each base built and run, a file server             |
|  [44]   | `bases_build_an_app/` (34 files)           | Node, lone, Python, Rust, .NET, and files workspaces                             |
|  [45]   | `engine_binary_arrives/` (12 files)        | Hand NuGet package, launcher, MSTest project, registry server, Linux image       |
|  [46]   | `systemd_keeps_a_unit/` (2 files)          | `apt` and `dnf` images booting systemd as PID 1                                  |

Reason for each verdict:

| [INDEX] | [PATH]                                     | [REASON]                                                                            |
| :-----: | :----------------------------------------- | :---------------------------------------------------------------------------------- |
|  [01]   | `Cargo.toml`                               | One target, its cases as modules (PLAN [07])                                        |
|  [02]   | `live.rs`                                  | Becomes `tests/live/main.rs` holding every case                                     |
|  [03]   | `support.rs`                               | Foundation; seven binaries restate its parts because they cannot read it            |
|  [04]   | `here.rs`                                  | 4 keep, 2 rebuild, 5 delete                                                         |
|  [05]   | `here/answered.rs`                         | 8 keep, 2 rebuild on a freed port, 1 delete                                         |
|  [06]   | `here/unmanaged.rs`                        | Real filesystem oracle; its `#![cfg(target_os = "macos")]` keeps it off Linux       |
|  [07]   | `docker_answers_at_the_named_version.rs`   | 1 rebuild, 1 delete (a `bollard` fact)                                              |
|  [08]   | `docker_installs_on_linux.rs`              | Only case of a Linux computer installing its own Docker                             |
|  [09]   | `signed_pull_reaches_the_daemon.rs`        | Real vendor registry                                                                |
|  [10]   | `ssh_holds_a_bare_machine.rs`              | Real `sshd` on a Lima stand-in                                                      |
|  [11]   | `registry_reaches_a_machine.rs`            | 1 keep, 1 delete (a planner judgment `tests/src/docker.rs` holds)                   |
|  [12]   | `local_runs_unchanged.rs`                  | `#[ignore]` no profile runs, expected text predates the engine's rows               |
|  [13]   | `plan_reads_the_secret_store.rs`           | Real vendor oracle                                                                  |
|  [14]   | `traffic_renews_a_deadline.rs`             | Body stays; its hand pipeline moves to the foundation                               |
|  [15]   | `ssh_reaches_docker_on_a_machine.rs`       | 3 keep, 3 delete (Tailscale facts, an arch-bound duplicate)                         |
|  [16]   | `launchd_keeps_a_job.rs`                   | 1 keep, 2 rebuild                                                                   |
|  [17]   | `postgres_image_holds_its_extensions.rs`   | 2 keep, 1 delete; its own copy of the socket helper                                 |
|  [18]   | `image_builds_over_grpc.rs`                | 2 keep, 2 rebuild, 2 delete (BuildKit facts)                                        |
|  [19]   | `up_serves_an_app.rs`                      | Only end-to-end CLI case; a wall-clock bound and a copied home                      |
|  [20]   | `ready_holds_until_the_probe_passes.rs`    | Mode column branching inside the helper, a sleep before a stop                      |
|  [21]   | `registry_read_answers_a_pull.rs`          | 6 keep, 1 delete (Docker Hub's pull count)                                          |
|  [22]   | `supervisor_carries_out_a_plan.rs`         | Real launchd through the driver                                                     |
|  [23]   | `guest_starts_under_its_home.rs`           | Change detectors on pins, a freed port                                              |
|  [24]   | `bucket_lock_refuses_a_second_holder.rs`   | Vendor facts; `store_locks_a_unit.rs` holds the engine's lock on both               |
|  [25]   | `session_outlives_its_caller.rs`           | Timing windows and a 12 s sleep decide the verdict                                  |
|  [26]   | `floor_keeps_pace_with_a_held_snapshot.rs` | Measurement; `a_lift_waits_…` of the store case holds the lift's behavior           |
|  [27]   | `plan_sees_a_hand_change.rs`               | Bodies stay; the pipeline moves to the foundation                                   |
|  [28]   | `tend_sweeps_this_computer.rs`             | Five partitions in one test, fixed sleeps, a property list edited by string replace |
|  [29]   | `queue_share_sends_once.rs`                | Step count by kind stands for the plan                                              |
|  [30]   | `parts_start_under_up.rs`                  | Name states `up`, which no line runs; 2 keep, 1 delete                              |
|  [31]   | `store_locks_a_unit.rs`                    | Real vendor, the store's own calls                                                  |
|  [32]   | `apply_brings_docker_to_local.rs`          | Bodies stay; the pipeline moves to the foundation                                   |
|  [33]   | `baseline_converges.rs`                    | 1 keep, 1 delete (the stand-in holds the owned machine's partition)                 |
|  [34]   | `member_image_reaches_one_digest.rs`       | 4 keep, 1 rebuild of an unreached partition                                         |
|  [35]   | `fixture_gives_each_test_a_database.rs`    | Real session process and PostgreSQL                                                 |
|  [36]   | `database_share_holds_its_grants.rs`       | 1 rebuild of an expected plan the code no longer gives, 1 keep                      |
|  [37]   | `shares_of_valkey_and_seaweedfs.rs`        | Real members                                                                        |
|  [38]   | `engine_binary_arrives.rs`                 | Packages its own stand-ins: a NuGet project and npm manifests the test writes       |
|  [39]   | `lima_alone_runs_docker.rs`                | 1 keep, 1 rebuild, 3 delete (Lima facts and the refuted agent form)                 |
|  [40]   | `systemd_keeps_a_unit.rs`                  | 9 keep, 2 rebuild; a hand list of test names; six concurrent musl builds            |
|  [41]   | `snapshot_equals_git.rs`                   | 14 keep, 3 rebuild; `Box::leak` holders; needs only `git`                           |
|  [42]   | `postgres_store_keeps_its_work.rs`         | 19 keep, 6 rebuild; one server per case                                             |
|  [43]   | `bases_build_an_app.rs`                    | 4 keep, 2 rebuild of a label the code computes                                      |
|  [44]   | `bases_build_an_app/` (34 files)           | Moves to `live-tests/fixtures/bases/`; Python pins 3.14 where ARCH 07 targets 3.15  |
|  [45]   | `engine_binary_arrives/` (12 files)        | `Zirbana.csproj` and `Engine.cs` stand for `packages/dotnet`, which does not exist  |
|  [46]   | `systemd_keeps_a_unit/` (2 files)          | Moves to `live-tests/fixtures/systemd/`; its user holds `NOPASSWD: ALL` (PLAN [07]) |

## [03]-[FINDINGS]

### [03.1]-[FOUNDATION]

Helpers restated per file, which the foundation of section 07 holds once:
- Docker context socket: `support.rs:59`, `postgres_image_holds_its_extensions.rs:52`, `member_image_reaches_one_digest.rs:46`, `database_share_holds_its_grants.rs:152`, `queue_share_sends_once.rs:127`, `postgres_store_keeps_its_work.rs:112`, `shares_of_valkey_and_seaweedfs.rs:72`, `parts_start_under_up.rs:55`; seven copies exist because those files are binaries of their own (`Cargo.toml:9-47`)
- Plan pipeline composed by hand (resolve, observe, read registries, `images`, `wanted`, `planned`, `applied`): `apply_brings_docker_to_local.rs:63-93`, `plan_sees_a_hand_change.rs:66-93`, `traffic_renews_a_deadline.rs:69-86`, `ready_holds_until_the_probe_passes.rs:60-79`
  - Binary holds the same sequence and offers no library seam for it (inferred from the four copies)
- Part started through store, catalog, planner, executor: `queue_share_sends_once.rs:125-156`, `database_share_holds_its_grants.rs:159-187`, `shares_of_valkey_and_seaweedfs.rs:115-142`, `parts_start_under_up.rs:93-117`
- Project cleared from `observed`: `queue_share_sends_once.rs:67-89`, `database_share_holds_its_grants.rs:66-88`, `parts_start_under_up.rs:151-173`, and `shares_of_valkey_and_seaweedfs.rs:79-103` with a `volumes_too` flag, the helper form `code:test` removes
- Project cleared through the `docker` CLI by name and label filters: `apply_brings_docker_to_local.rs:95-109`, `traffic_renews_a_deadline.rs:95-113`; 22 calls of `Command::new("docker")` across the package, where the engine itself holds no `docker` client (ARCH 03)
- Lima home with a `limactl` wrapper and a deleting `Drop`: `guest_starts_under_its_home.rs:75-102`, `lima_alone_runs_docker.rs:45-92`, `ssh_holds_a_bare_machine.rs:32-49`, `baseline_converges.rs:130-159`, `docker_installs_on_linux.rs:36-55`
- Stand-in guest made from the engine's guest base: `ssh_holds_a_bare_machine.rs:60-73` and `baseline_converges.rs:171-195`, the same 15 lines
- Polls: `support.rs:147` (sync, 1 s), `up_serves_an_app.rs:38` and `fixture_gives_each_test_a_database.rs:161` (async), `support.rs:135` (launchd status); `awaited` returns its last read when the wait ends unmet (`support.rs:156`), so each caller asserts again
- SQLSTATE of a result: `queue_share_sends_once.rs:168`, `database_share_holds_its_grants.rs:136`, `postgres_store_keeps_its_work.rs:160`
- Doppler project and Cloudflare bucket calls: `plan_reads_the_secret_store.rs:65-71,99-122` and `store_locks_a_unit.rs:91-111,257-302`, the same definition at `plan_reads_the_secret_store.rs:76-86` and `store_locks_a_unit.rs:267-276`
- B2's region parsed from its endpoint text: `bucket_lock_refuses_a_second_holder.rs:78`, `store_locks_a_unit.rs:236`
- Zig wrappers of a musl build: `support.rs:182-197` and `engine_binary_arrives.rs:189-203`, one script twice
- 404 read as absence: 30 arms across 17 files
- `busybox@sha256:80e38f9a…` spelled in 12 files (PLAN [06] counts 14 with `tests/src`)
- `SYSTEM` chosen by `cfg_select!`: `support.rs:29`, `fixture_gives_each_test_a_database.rs:31`, `member_image_reaches_one_digest.rs:42`, `queue_share_sends_once.rs:108`, `apply_brings_docker_to_local.rs:64`, `plan_sees_a_hand_change.rs:70`, `traffic_renews_a_deadline.rs:70`, `up_serves_an_app.rs:57`, `baseline_converges.rs:94`
- Error enums of the same variants per file (`Untried`, `Unstarted`, `Unplanned`, `Unapplied`, `Failed`, `Trial`), and `crate::bases_build_an_app::Trial` read by `snapshot_equals_git.rs:22` and `image_builds_over_grpc.rs:17` where no build is involved
- `crate::ssh_reaches_docker_on_a_machine::{Untried, machine}` read by `floor_keeps_pace_with_a_held_snapshot.rs:19`, `registry_reaches_a_machine.rs:28`, `image_builds_over_grpc.rs:18`: a case module serving as a helper module

### [03.2]-[RELIABILITY]

Real-clock waits that decide a verdict, against `code:test` [05] row 08 and `rust:testing` smell 14:
- `here.rs:166` sleeps 300 ms and reads `is_finished` to prove a second lock holder waited
- `here/answered.rs:27` draws a port, frees it, and probes it (`:47`, `:107`); `:110` sleeps 1.5 s before binding it:
  - Another process can take the port
  - `snapshot_equals_git.rs:484-486` already reserves a port by a bound, unlistened `TcpSocket`
- `guest_starts_under_its_home.rs:174` frees a port before `docker run --publish`
- `ready_holds_until_the_probe_passes.rs:124` sleeps 2 s before stopping the probed container; `:109-115` polls `inspect` every 100 ms where Docker's event stream names the start
- `session_outlives_its_caller.rs:165-166` asserts removal between 10 and 15 s and exit between 70 and 90 s:
  - `:204` sleeps 12 s before reading what remains
  - PLAN [07] records this group's load failures
- `lima_alone_runs_docker.rs:294`, `:309`, `:330` sleep 1 s and 12 s, `:301-308` kills in a loop of 6,000 tries 20 ms apart:
  - PLAN [07] records its intermittent failure
- `launchd_keeps_a_job.rs:126` waits up to 20 s for a second run that the `finished` row never makes, proving absence by a timeout
- `snapshot_equals_git.rs:534`, `:549`, `:628` sleep 100 ms after a daemon is let go
- `postgres_store_keeps_its_work.rs` at each line:
  - `:280` (1.5 s for a 1 s lease)
  - `:335` and `:820` (700 ms to infer a lock wait, where `pg_locks` or `pg_stat_activity.wait_event` names it)
  - `:366` and `:371` (1 s and 2.5 s around a 3 s sleep step)
  - `:851` (1.1 s for a 1 s retention)
  - `:690` (60 to 83 lease calls in 40 s)
- `tend_sweeps_this_computer.rs:223`, `systemd_keeps_a_unit.rs:337` sleep 500 ms before reading a rotated log
- `up_serves_an_app.rs:174` asserts removal took at least 8 s, which a change of the 10 s grace breaks with behavior intact
- `registry_read_answers_a_pull.rs:98-102` compares Docker Hub's anonymous pull count before and after, which any pull from the same address moves:
  - `nextest.toml` gives it every thread of this computer and no other
- `systemd_keeps_a_unit.rs:451` builds the musl `live` binary in each of six rows at once (PLAN [09] records one row reading a half-written artifact)

### [03.3]-[ORACLES]

Expected values whose one source is production code:
- `here.rs:242` builds the expected `limactl` lines from `steps`, `here.rs:211` and `:223` from `LISTED`, `here.rs:262` the first refused step from `steps`
- `bases_build_an_app.rs:125,130` computes the expected `zirbana.build` label with the catalog's own `rebuild`, read by `each_base_builds_…`, `a_folder_of_files_…`, and `image_builds_over_grpc.rs:108`
- `snapshot_equals_git.rs:555,639` restate the port range formula `(port - 28_672 + 1) % 4_096 + 28_672`
- `docker_answers_at_the_named_version.rs:22-23` restates the install command from `SCRIPT`, `SCRIPT_SHA256`, `RELEASE`
- `shares_of_valkey_and_seaweedfs.rs:374` expects `policy(share, false)` of the planner
- `database_share_holds_its_grants.rs:197` pins `FOLDER_SHA256`, with no derivation stated (inferred recorded from a run)
- `guest_starts_under_its_home.rs:70-71,135` pin `limactl version 2.3.0` and a script of 23,957 bytes: change detectors that fail at each pin bump with behavior intact
- `systemd_keeps_a_unit.rs:335` expects `rotated: 4`, a count with no stated source

Weak, blind, or unreached:
- `member_image_reaches_one_digest.rs:175` "with no registry answering" never stops a registry:
  - Case passes because the catalog's `BUILT` digests are held by neither registry (PLAN [09], `crates/catalog/src/postgres.rs`)
  - `:194-198` asserts Colima's Docker on this Mac's architecture
- `image_builds_over_grpc.rs:137-153`: both rows match `Unsolved { source: _ }`, so the secret-mount row passes for any refusal
- `image_builds_over_grpc.rs:84-85` asserts the base absent before the case, so one aborted run fails every later one
- `queue_share_sends_once.rs:244-264` counts four step kinds, which a swapped kind passes
- `database_share_holds_its_grants.rs:296-309` expects no `Step::Limits`, which PLAN [07] states every share plan now ends with
- `parts_start_under_up.rs:119-133` renders each change to text before comparing; `baseline_converges.rs:248-255` maps `Act` to words
- `fixture_gives_each_test_a_database.rs:322` (`starts_with("t_") && port > 0`), `apply_brings_docker_to_local.rs:175,183,186` (`any`, `!=` inside `assert!`), `ssh_holds_a_bare_machine.rs:81-82` (3 substrings of a rendered error), `store_locks_a_unit.rs:307` (`starts_with`)
- `here/answered.rs:21,25`: the probe resolves under `Os::Linux` and runs under `Os::Macos` on every host
- `ssh_reaches_docker_on_a_machine.rs:158` expects an amd64 machine, a fact of the person's machine and not of the engine
- `baseline_converges.rs:92-126` asserts inside a helper 2 cases call

### [03.4]-[DEPENDENCY_FACTS]

Cases whose oracle is a vendor's or crate's behavior with no decision of the engine between, `rust:testing` smell 09, which this inventory deletes and whose facts `STANDARD` 03 and the research files already record:
- `bollard`: `here.rs:80` (URL-safe base64 of `X-Registry-Auth`), `here.rs:116` (the client timeout the test sets), `docker_answers_at_the_named_version.rs:36` (a wait outlasting it, `STANDARD.md:225`)
- `std`: `here.rs:159` (`File::lock` blocks a second holder, `STANDARD.md:212`)
- BuildKit: `image_builds_over_grpc.rs:53` (Git source checksum), `:156` (cache mounts persist)
- Tailscale SSH: `ssh_reaches_docker_on_a_machine.rs:100` (method `none` admitted), `:140` (`direct-streamlocal` policy)
- Lima: `lima_alone_runs_docker.rs:161` (resize, MiB refusal, release raise by `limactl` itself), `:358` (`UNIX_PATH_MAX` check)
- Docker Hub: `registry_read_answers_a_pull.rs:72` (HEAD reads count against no limit)
- R2 and B2: `bucket_lock_refuses_a_second_holder.rs:198` (conditional write answers)

### [03.5]-[CLEANUP]

- `snapshot_equals_git.rs:137,153` leak a `git daemon` holder and a listener task for the runtime's life (PLAN [09])
- `fixture_gives_each_test_a_database.rs:342` removes the pooler with no `v: true`, leaving its anonymous volume (PLAN [09])
- `signed_pull_reaches_the_daemon.rs:71-73`, `image_builds_over_grpc.rs:69-74`: removal runs only past a passing step, so a failure leaves the image
- `launchd_keeps_a_job.rs:76-90` and `supervisor_carries_out_a_plan.rs:25-31` load into the person's own `gui/<uid>` domain and `~/Library/LaunchAgents`; PLAN 02.11 records six `print-disabled` overrides earlier cases left, which no case or command removes
- `baseline_converges.rs:313` runs `rm -rf /var/lib/zirbana` on a person's machine, guarded only by an absence read at `:302`
- `session_outlives_its_caller.rs:180-192`, `tend_sweeps_this_computer.rs:106-117` refuse to run when any other session's objects exist on this Docker, which fails a developer's run rather than isolating it
- Cleanup elsewhere is sound: each case clears its project before and after, and Drop guards delete Lima guests, boot out jobs, and remove containers

### [03.6]-[NAMES_AND_FORMS]

- `parts_start_under_up.rs` runs no `up`; its cases start parts through store and planner
- `postgres_store_keeps_its_work.rs:195-357` names cases `w1_` to `w8_`, numbers of a research list (`work-model.md`), where `code:test` [05] row 01 takes the behavior
- `systemd_keeps_a_unit.rs:436-450` keeps a hand list of 13 inner test names, compared as strings with lines parsed from libtest's text output (`:459`)
- `docker_installs_on_linux.rs:20` and `:67` escape arguments by hand where `shlex` is the ledger's crate (`STANDARD.md:188`)
- `live.rs:1` and the per-binary `#![feature(deref_patterns)]` (`member_image_reaches_one_digest.rs:1`, `database_share_holds_its_grants.rs:1`) keep the package on nightly; `here::`, which the gate runs, reads `error_reporter` and `exit_status_error` only
- `here/unmanaged.rs:1`, `supervisor_carries_out_a_plan.rs:1`, `launchd_keeps_a_job.rs:1`, `tend_sweeps_this_computer.rs:1`, `lima_alone_runs_docker.rs:1`, `local_runs_unchanged.rs:1` gate by `#![cfg]` inside the file and `live.rs:4,25` gate 2 more at the `mod` line: 2 places for one choice
- `engine_binary_arrives.rs:221-246` writes the per-platform npm manifests and the launcher's `optionalDependencies` itself, so the trial packages its own construction:
  - ARCH 04.4 gives that work to the release job, which does not exist yet
  - PLAN [07] records that renaming `os` and `cpu` leaves its pnpm half green
- `engine_binary_arrives/linux.Dockerfile:1-8` pins .NET SDK 11.0.100, Node 26.13.1, uv 0.13.9, pnpm 12.23.0, and Python 3.15.2 outside `.config/mise.toml`, where `cargo xtask bump` reaches no pin
- `bases_build_an_app/python/services/.python-version` and its `pyproject.toml` files state 3.14 where ARCH 07 shapes for 3.15
- Fixture trees sit under `tests/` beside the cases, read by `CARGO_MANIFEST_DIR` joins (`bases_build_an_app.rs:79`, `engine_binary_arrives.rs:167`, `systemd_keeps_a_unit.rs:413`), with `.gitignore:12-13` and `pyproject.toml:16` naming the path (PLAN [07])

## [04]-[TESTS]

One entry per file; `+n` counts a function's rows when they differ from one.

- `here.rs`:
  - Keep: `every_request_names_the_version…`, `an_upgraded_call…`, `a_socket_with_no_daemon…`, `a_folder_with_no_guest…` (+3)
  - Rebuild: `a_listing_that_ends_other_than_0…`, `a_refused_step_ends_the_rest` (+2): literal command lines in place of `LISTED` and `steps`
  - Delete: `a_pulls_credential…`, `a_daemon_that_never_answers…`, `a_second_command_waits…` (dependency facts); `a_guest_is_seen…`, `each_step_runs_in_turn…` (tautological, held by the real guest case)
- `here/answered.rs`:
  - Keep: `tcp_…_accepted`, `tcp_…_ipv6…`, `http_probe_passes_below_400` (+2), `http_probe_names_…_400` (+2), `http_probe_…_never_answers…`, `exec_probe_slower…`, `exec_probe_that_exits_1…`, `notify_waits_for_nothing`
  - Rebuild: `tcp_probe_of_a_port_nothing_holds…`, `probe_passes_once_a_late_listener…`: a bound, unlistened socket in place of a freed port
  - Delete: `exec_probe_passes_on_exit_0` (the pass partition `exec_probe_slower…` holds)
- `here/unmanaged.rs`:
  - Keep: both
- `docker_answers_…`:
  - Rebuild: `an_older_daemon_refuses…`: the variant and Docker's own refusal, not a restated command
  - Delete: `a_wait_on_an_exit_outlasts_the_limit`
- `docker_installs_on_linux.rs`:
  - Keep: `docker_installs_on_a_fresh_linux_guest`, `docker_answers_inside_a_guest` (its payload)
- `signed_pull_…`:
  - Keep: both
- `ssh_holds_a_bare_machine.rs`:
  - Keep: `a_bare_machine_holds…`
- `registry_reaches_a_machine.rs`:
  - Keep: `an_image_built_here_runs_on_a_machine…`
  - Delete: `a_docker_listing_insecure_registries…` (2 dind daemons feed `tunnelled`, a pure judgment `tests/src/docker.rs` reads)
- `local_runs_unchanged.rs`:
  - Delete: `a_plan_changes_nothing…` (ignored, stale; `up_serves_an_app.rs` and `apply_brings_docker_to_local.rs` hold its partitions)
- `plan_reads_the_secret_store.rs`:
  - Keep: `a_named_plan_reads_the_config…`
- `traffic_renews_a_deadline.rs`:
  - Keep: `traffic_past_the_floor_renews…`
- `ssh_reaches_docker_…`:
  - Keep: `a_host_key_other_than…`, `a_command_answers_both_streams…`, `a_file_lands_whole…`
  - Delete: `tailscale_ssh_admits…`, `dockers_socket_is_refused…` (Tailscale facts), `the_machines_docker_answers…` (amd64 bound; 3 machine cases hold `dial-stdio`)
- `launchd_keeps_a_job.rs`:
  - Keep: `the_timer_runs_its_copy…` (+2)
  - Rebuild: `a_property_list_of_mode_0600_loads…` (+3): through the driver's `changed`, not `install` and `bootstrap` by hand; `a_job_kept_on_failure_restarts…` (+4): launchd's own run count, no 20 s wait for absence
- `postgres_image_…`:
  - Keep: `the_image_offers_the_extensions…`, `every_listed_extension_is_created…`
  - Delete: `pgbouncer_takes_a_client…` (held by `parts_start_under_up.rs`, `fixture_…`, `up_…`)
- `image_builds_over_grpc.rs`:
  - Keep: `two_builds_of_one_tree_give_one_image_id`, `an_app_builds_on_a_machine_s_docker…`
  - Rebuild: `a_base_image_the_daemon_holds_no_image_of…`: remove the base first; `a_build_refused…`: the failing step alone, the secret row a BuildKit fact
  - Delete: `a_snapshot_whose_commit_is_not_its_checksum…`, `a_cache_mount_keeps…`
- `up_serves_an_app.rs`:
  - Rebuild: `up_starts_each_part…`: no wall-clock bound, the foundation's home, values decoded from `exec` by the app file's names
- `ready_holds_…`:
  - Rebuild: `a_started_container_is_ready…` (+15): one table per stop kind, Docker's events in place of polls and the 2 s sleep
- `registry_read_answers_a_pull.rs`:
  - Keep: `a_public_image_is_read_anonymously…` (+2), `a_repository_no_anonymous_read…` (+3), `a_private_repository_is_read_signed…` (+2), `a_public_image_stays_anonymous…`, `a_credential_its_registry_refuses…`, `a_reference_its_registry_does_not_answer…` (+2)
  - Delete: `a_public_image_at_docker_hub…counts_against_no_pull_limit`
- `supervisor_carries_out_a_plan.rs`:
  - Keep: all four
- `guest_starts_under_its_home.rs`:
  - Rebuild: `a_program_is_fetched_again…`: compare with the first fetch, not a pinned version; `the_guest_is_made_restarted…`: no pin literals, a reserved port
- `bucket_lock_…`:
  - Delete: `a_second_writer_of_a_held_lock_is_refused` (+2)
- `session_outlives_its_caller.rs`:
  - Rebuild: `session_removes_a_killed_callers_objects…`: order by the session process's exit and Docker's events, no windows; `tend_removes_what_a_killed_session_process_left`: no 12 s sleep
- `floor_keeps_pace_…`:
  - Delete: `a_lifted_floor_completes_at_the_send_rate…`
- `plan_sees_a_hand_change.rs`:
  - Keep: all eight
- `tend_sweeps_this_computer.rs`:
  - Rebuild: `timer_runs_one_sweep…`: one case per partition it holds, no sleeps, the timer's label set through its own type
- `queue_share_sends_once.rs`:
  - Rebuild: `a_send_committed_in_one_apps_database…`: the whole plan compared, not a count of four kinds
- `parts_start_under_up.rs`:
  - Keep: `valkey_reads_its_acl_file…`, `postgresql_keeps_its_data…`
  - Delete: `seaweedfs_answers_its_health_check…` (the kept-port partition the other 2 hold)
- `store_locks_a_unit.rs`:
  - Keep: all four
- `apply_brings_docker_to_local.rs`:
  - Keep: all six
- `baseline_converges.rs`:
  - Keep: `on_a_stand_in_one_path_brings…`
  - Delete: `on_an_owned_machine…` (the stand-in runs the same helper; it deletes a folder of a person's machine)
- `member_image_…`:
  - Keep: `two_builds_from_nothing…` (+2), `a_build_that_reaches_another_digest…`, `one_index_in_two_registries…`, `the_older_image_store_names…`
  - Rebuild: `with_no_registry_answering…`: routes that answer nothing, stated by the case, and no assertion of this computer's runtime
- `fixture_gives_each_test_a_database.rs`:
  - Keep: all 3
- `database_share_holds_its_grants.rs`:
  - Keep: `a_failed_folder_leaves_its_database_fresh…`
  - Rebuild: `database_shares_hold_their_grants…`: expected plan of today's steps, `Limits` among them, and a derived folder hash
- `shares_of_valkey_and_seaweedfs.rs`:
  - Keep: all 3
- `engine_binary_arrives.rs`:
  - Rebuild: `…on_this_mac`, `…on_linux` (+2, the ignored x64 row deleted): the product's packages and release manifests, not the test's own
- `lima_alone_runs_docker.rs`:
  - Keep: `two_engine_starts_at_once…`
  - Rebuild: `an_agent_of_plain_starts…`: the agent the engine writes, bounded by Lima's own state, no sleeps
  - Delete: `a_guest_resized_and_raised…`, `a_home_passes_lima_s_socket_check…` (Lima facts), `a_killed_agent_s_guest…` (the `--foreground` form no engine path writes)
- `systemd_keeps_a_unit.rs`:
  - Keep: `inside_a_unit_is_loaded…` (+2), `inside_a_manual_unit…` (+2), `inside_a_running_unit…` (+2), `inside_a_unit_whose_scope_changes…`, `inside_the_tend_timer_is_enabled…`, `inside_the_tend_timer_runs_its_copy…`, `inside_the_install_writes_the_copy…`, `inside_memory_and_processors…`, `inside_each_argument_reaches…`
  - Rebuild: `inside_a_log_a_sweep_rotates…`: no 500 ms sleep, a rotation count with a source; `the_driver_carries_out_each_change…` (+6): one build before the rows, the runner's own listing in place of 13 names
- `snapshot_equals_git.rs`:
  - Keep: `a_snapshot_is_the_tree_git_writes…` (+17), `a_second_snapshot…`, `a_snapshot_states_head…`, `a_snapshot_states_a_moved_submodule…` (+2), `a_snapshot_states_whether…` (+2), `a_clean_tree_names_head`, `a_laptop_s_uncommitted_work…`, `a_snapshot_limited_by_pathspecs…`, `a_path_no_builder_can_take…` (+12), `a_submodule_remote_no_connection…`, `a_submodule_remote_that_never_answers…`, `a_file_taken_from_the_disk…`, `a_folder_outside_git…`, `a_folder_below_a_repository_s_root…` (+2)
  - Rebuild: `git_daemon_serves…`, `one_repository_keeps_one_port…`, `a_port_another_socket_holds…` (+3): the daemon's exit awaited, no sleeps, the next port as a stated value
- `postgres_store_keeps_its_work.rs`:
  - Keep: `w1`, `w2`, `w3`, `w4`, `w6`, `a_step_returns…`, `install_again…`, `store_merges_a_key…`, `store_retries_after_a_delay…`, `store_cancels_at_a_timeout…`, `sends_made_at_once…`, `sender_role…`, `transfer_of_compressible…`, `store_renews_a_running_lease…`, `workers_on_one_url…`, `schedule_copies…`, `stream_takes_its_outbox…`, `stream_past_its_allocation…`, `a_lift_waits…`
  - Rebuild: `w5`, `w8`, `retention_removes…`: lapse set by SQL as `w6` does; `w7`, `partition_detaches…`: the wait read from `pg_locks`; `task_renews_a_lease…`: no call-count window
- `bases_build_an_app.rs`:
  - Keep: `uv_and_dotnet_closures…` (+2), `pnpm_closure_equals_what_pnpm_lists…`, `an_evaluation_runs_once…`, `a_failed_evaluation…`
  - Rebuild: `each_base_builds_its_app…` (+5), `a_folder_of_files_is_served…`: labels compared between 2 builds of one input, not with `rebuild`

Kept cases that hold the strongest oracles: `snapshot_equals_git.rs` against `git write-tree` of a copied index, `registry_read_answers_a_pull.rs` against Docker's own `inspect_registry_image`, `pnpm_closure_equals_…` against `pnpm list`, the systemd and launchd cases against the managers themselves, `postgres_image_holds_its_extensions.rs` against `pg_available_extension_versions`, and `store_locks_a_unit.rs` against R2.

## [05]-[SPLIT]

Facts of this scope that bear on whether `tests` and `live-tests` stay 2 packages:

| [INDEX] | [NEEDS]                                                                    |
| :-----: | :------------------------------------------------------------------------- |
|  [01]   | Nothing past the process: fake sockets, stand-in programs, loopback, files |
|  [02]   | `git` and `git daemon` on loopback alone                                   |
|  [03]   | Docker of the current `docker` context                                     |
|  [04]   | Launchd of macOS, in the person's own domain                               |
|  [05]   | Lima `vz` guests on Apple silicon                                          |
|  [06]   | Privileged systemd containers on that Docker                               |
|  [07]   | Person's machine on the tailnet                                            |
|  [08]   | Vendor accounts                                                            |
|  [09]   | `npm`, `pnpm`, `uv`, `dotnet`, `zig`, and a Linux image                    |

Selection of each row today:

| [INDEX] | [SELECTED_TODAY]                                                        |
| :-----: | :---------------------------------------------------------------------- |
|  [01]   | Gate, `default-filter … & test(/^here::/)` (`nextest.toml:6`)           |
|  [02]   | Live profile only, though it reaches no system past this computer       |
|  [03]   | Live profile, groups `image` and `sweep`, `threads-required`            |
|  [04]   | `#![cfg(target_os = "macos")]` in each file                             |
|  [05]   | Group `lima`, one at a time; `live.rs:4,25` and file `cfg`s             |
|  [06]   | Outer case runs ignored inner cases by `--include-ignored`              |
|  [07]   | `ZIRBANA_TRIAL_MACHINE`, `ZIRBANA_TRIAL_HOST_KEY`; unset fails the case |
|  [08]   | Unset fails the case                                                    |
|  [09]   | Its own binary, a 20-minute override                                    |

Files of each row:
- Row [01]: `here.rs`, `here/answered.rs`, `here/unmanaged.rs`
- Row [02]: `snapshot_equals_git.rs`
- Row [03]: `apply_…`, `plan_sees_…`, `traffic_…`, `ready_…`, `docker_answers_…` (dind), `postgres_image_…`, `member_image_…`, `image_builds_…`, `bases_…`, `parts_…`, `shares_…`, `database_share_…`, `queue_share_…`, `postgres_store_…`, `session_…`, `fixture_…`, `up_…`
- Row [04]: `here/unmanaged.rs`, `launchd_…`, `supervisor_…`, `tend_…`, `local_runs_…`
- Row [05]: `guest_…`, `lima_alone_…`, `ssh_holds_…`, `baseline_…`, `docker_installs_on_linux.rs`
- Row [06]: `systemd_keeps_a_unit.rs`
- Row [07]: `ssh_reaches_…`, `registry_reaches_…`, `image_builds_…` (one case), `floor_…`, `baseline_…` (one case)
- Row [08]: `registry_read_…`, `signed_pull_…` (`DOCKER_AUTH_CONFIG`), `store_locks_…`, `plan_reads_…`, `bucket_lock_…` (`DOPPLER_TOKEN`, `CLOUDFLARE_*`, `R2_*`, `BACKBLAZE_*`)
- Row [09]: `engine_binary_arrives.rs`

Selection facts:
- One nextest profile, `live`, runs the whole package (`nextest.toml:18-19`):
  - Cases are chosen by `-E 'test(/^module::/)'` or `binary_id`
  - No filter knows which systems a computer holds
  - Run without a tailnet machine or a vendor variable fails those cases by `Unset` rather than leaving them out
- `#[ignore]` serves 2 unrelated ends: inner cases a container or guest runs (`docker_installs_on_linux.rs:23`, `systemd_keeps_a_unit.rs:91-372`), and 2 dead cases no profile runs (`local_runs_unchanged.rs:54`, `engine_binary_arrives.rs:376`)
- Group `sweep` and `threads-required = "num-test-threads"` exist because cases share one Docker whose every session object `tend` reads (`nextest.toml:60-70`, `:126-129`), the isolation a label per run would give each case
- Row [01] sits in `live-tests` for a crate edge alone: `drivers` is named by `zirbana-cli` and `live-tests` only (`ARCH.md:616,620`), and `tests` reads every engine crate but `drivers` (`ARCH.md:542`)
  - Its cases reach nothing outside the process
- Row [02] reaches nothing but a program the deploying computer already holds (ARCH 03), the same standing as row [01]
- Every other row needs a system the gate's computer may lack, and rows [04] to [08] a system a hosted runner lacks:
  - Inferred: a GitHub runner holds Docker but no Lima, no launchd of a console user, no tailnet machine, no vendor secret

## [06]-[PEERS]

| [INDEX] | [PEER_DESIGN]                                                                                          |
| :-----: | :----------------------------------------------------------------------------------------------------- |
|  [01]   | Ryuk's label held by a connection, every object of a run labelled and reaped after the last close      |
|  [02]   | One server per run and a template copy per test (`postgresql_embedded`, Testcontainers modules beside) |
|  [03]   | Lima, BuildKit, and K3s run as themselves, and Zirbana's work is the form it writes                    |
|  [04]   | Observed state, a pure reconcile, and an executor as 3 seams (Compose v5)                              |
|  [05]   | Incus system containers from `images:debian/13/cloud` as the machine stand-in, booting cloud-config    |
|  [06]   | Register of every file and unit the engine wrote, removal deleting exactly those (system-manager)      |

Source and change of each peer:
- Peer [01]:
  - Source: `peers-work.md` 04.2 row 01
  - Change: Every Docker case labels what it makes with one run label the session process reaps; the four `cleared` copies and the `Foreign` refusals go
- Peer [02]:
  - Source: `peers-work.md` 04.1 row 18, `peers-stores.md` row 39, DESIGN 21.3
  - Change: `postgres_store_keeps_its_work.rs:111-158` starts one container per case; the engine's own fixture serves the 25 cases
- Peer [03]:
  - Source: `peers-compute.md` 04, 05
  - Change: Trials of Lima's and BuildKit's own behavior leave (`lima_alone_runs_docker.rs:161,358`, `image_builds_over_grpc.rs:53,156`)
- Peer [04]:
  - Source: `peers-compute.md` 02 verdict
  - Change: All 4 hand pipelines read one library entry the binary also calls, so a case proves the binary's sequence
- Peer [05]:
  - Source: `peers-work.md` 04.1 row 07, DESIGN 04.8
  - Change: `ssh_holds_a_bare_machine.rs:60-73` and `baseline_converges.rs:171-195` boot Lima guests from the engine's own guest base, which runs no cloud-config
- Peer [06]:
  - Source: `peers-compute.md` 01
  - Change: `baseline_converges.rs:231-233` and `:276` read removal by `test -e` and `grep -c` over folders; a register gives the oracle

## [07]-[FOUNDATION]

What the one binary holds once, from the copies of section 03.1:
- `live-tests/tests/live/main.rs` with each case a module and the features its cases read, `live-tests/fixtures/<case>/` for the 3 trees (PLAN [07])
- One Docker reach, read by every Docker case:
  - Engine's own endpoint under a home of the case, symlinked to the context's socket where the endpoint lies in the home (`support.rs:42-57`)
- One plan entry, one part start, one project clear by run label, and one Lima stand-in
- One PostgreSQL server per binary with a database per case, and one poll bounded by the system's own signal
- One engine build before every case, through Cargo's artifact edge or `cargo build`'s messages (`support.rs:159-176`), and one musl build the guest and container cases share (`support.rs:178-200`)
- One error type for the foundation's calls, in place of 22 per-file enums
- Capability selection by the systems a computer holds, so a missing machine or credential leaves its cases out by name (inferred need, section 05)

## [08]-[LACKS]

Promises of DESIGN and PLAN this scope holds no case for:
- DESIGN 21.2: crate `zirbana`, the Rust fixture client, does not exist (`crates/` holds no `zirbana`), so `fixture_gives_each_test_a_database.rs:114-157` writes JSON-RPC by hand; no case takes a Python or C# fixture
- DESIGN 21.4: no case of a queue, stream, cache, or bucket fixture
- DESIGN 04.8: no Incus stand-in, no cloud-config booted byte for byte, no first-boot rule
- PLAN 02.11: trials [01] to [14], [16], [18] to [20], and [31] to [34] have no case; [15] alone is held (`two_builds_of_one_tree_give_one_image_id`, `two_builds_from_nothing…`), and [17] in part (`shares_of_valkey_and_seaweedfs.rs:228-234` probes `-NOAUTH`, never `-LOADING`)
- PLAN [07]:
  - Signed registry with no `DOCKER_AUTH_CONFIG` credential exiting 65
  - System file or raised command on a root login with no `sudo`
  - Daemons side on a Linux host without systemd
  - `limits.ini` rewritten with `SIGHUP`
  - `dial-stdio` exiting 1
  - Valkey's closed port against a wrong password
  - Foreign `0.0.0.0` listener on macOS
  - `LimitNOFILE` of `wat`
  - Manual unit that exited 0
  - 2 failing remotes
  - `up` printing no line for a portless part
  - `tend --system`
- ARCH 04.3: no case reads the release's own per-platform manifests, since no release job writes them

## [09]-[JUDGMENT]

Test bodies are a sound base and the harness is not. Most kept cases ask the real system or an independent program for the answer: `git` for trees, Docker for digests, `pnpm` for closures, launchd and systemd for jobs, PostgreSQL for grants, R2 for locks. Those 119 bodies move into one binary nearly as written. The harness should be written again whole. It is ten binaries that cannot share a helper, so the socket helper exists eight times, the plan pipeline four times, part starts and clears four times each, and the Lima home five times. Real-clock waits decide verdicts in 13 files. Nothing selects a case by the systems a computer holds, and 3 fixture trees sit beside the code. Rebuilding the harness in place keeps the ten-target form that causes every copy, so it is written new as one binary over one foundation. 35 cases are rebuilt to drop a sleep, a freed port, or an oracle the code computes, and 23 go: dependency facts, measurements, dead ignores, and partitions another case holds.
