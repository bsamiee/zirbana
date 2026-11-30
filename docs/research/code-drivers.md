# [CODE_DRIVERS]

Inventory of `crates/drivers`, read whole on 2026-11-29: 25 files, 4,337 lines, every line of every file. Paths below are relative to `crates/drivers/src` unless they name another root. Crate facts were read in `~/.cargo/registry/src` at the version `Cargo.lock` pins, and newest releases on crates.io the same day. Findings marked inferred rest on reading alone, with no trial.

## [01]-[FILES]

Each file, what it does, and the DESIGN section it serves:

| [INDEX] | [PATH]                  | [LINES] | [DOES]                                                    | [DESIGN]          |
| :-----: | :---------------------- | :-----: | :-------------------------------------------------------- | :---------------- |
|  [01]   | `../Cargo.toml`         |   68    | Manifest, 52 dependency rows                              | STANDARD 03       |
|  [02]   | `lib.rs`                |   49    | Module list, exports, file-lock functions                 | ARCHITECTURE 06.5 |
|  [03]   | `error.rs`              |   304   | One `DriverError` of 57 variants, `Call`, `At`, refusals  | All               |
|  [04]   | `docker.rs`             |   387   | Custom transport, reads, uploads, every container change  | 17.2, 17.6, 17.9  |
|  [05]   | `docker/access.rs`      |   65    | Linux Docker install and `sg docker` rerun                | 17.3              |
|  [06]   | `docker/context.rs`     |   88    | Closure reading in a helper container, kept on disk       | 23.3              |
|  [07]   | `docker/guest.rs`       |   82    | Lima fetch, guest listing, `limactl` steps                | 17.4              |
|  [08]   | `docker/probe.rs`       |   86    | Start gate: health events, probe helper loop              | 18.4              |
|  [09]   | `docker/registry.rs`    |   80    | Tunnelled registry start, push, manifest read back        | 23.7              |
|  [10]   | `docker/solve.rs`       |   189   | One `Control.Solve` over h2c, base pulls, status watch    | 23.5              |
|  [11]   | `docker/sweep.rs`       |   166   | `tend` reads of Docker, renewals, removals                | 18.6, 19.6        |
|  [12]   | `fetch.rs`              |   113   | HTTP/1 exchange on a stream, pinned downloads, unpack     | 03, 17.4          |
|  [13]   | `git.rs`                |   453   | Working-tree snapshot by `gix`, `git daemon` serving      | 23.2, 23.5        |
|  [14]   | `machine.rs`            |   53    | Baseline read and four converge steps over SSH            | 16.3              |
|  [15]   | `registry.rs`           |   82    | Manifest `HEAD` reads under the planner's judgment        | 17.8              |
|  [16]   | `secrets.rs`            |   47    | Doppler download of one config                            | 22.6              |
|  [17]   | `share.rs`              |   127   | `Procedure`, record lookups, dispatch per member          | 06.6              |
|  [18]   | `share/postgres.rs`     |   457   | Database shares, fixtures, structure folder read          | 07.5, 21.3        |
|  [19]   | `share/seaweedfs.rs`    |   261   | Bucket shares through presigned S3 and IAM calls          | 09.3, 09.4        |
|  [20]   | `share/traefik.rs`      |   21    | Proxy routers file read and write                         | 15.4              |
|  [21]   | `share/valkey.rs`       |   131   | ACL users through `redis`                                 | 08.3              |
|  [22]   | `ssh.rs`                |   278   | One `russh` client: exec, staging, forwards, `dial-stdio` | 16.2, 17.5        |
|  [23]   | `supervisor.rs`         |   453   | Daemon reads, writes, probes, and the engine folder trim  | 18.4, 19          |
|  [24]   | `supervisor/launchd.rs` |   96    | `launchctl` steps per DESIGN 19.4                         | 19.2, 19.4        |
|  [25]   | `supervisor/systemd.rs` |   201   | `systemctl` steps per DESIGN 19.4                         | 19.2, 19.4        |

Verdict of each file and its reason:

| [INDEX] | [PATH]                  | [VERDICT] | [REASON]                                                      |
| :-----: | :---------------------- | :-------- | :------------------------------------------------------------ |
|  [01]   | `../Cargo.toml`         | Keep      | Rows follow the ledger; changes follow the rebuilds           |
|  [02]   | `lib.rs`                | Rebuild   | Lock operations sit in `lib.rs`, which holds no operation     |
|  [03]   | `error.rs`              | Rebuild   | One flat error for eleven drivers, coined variant names       |
|  [04]   | `docker.rs`             | Rebuild   | Transport sound; `changed` holds executor decisions           |
|  [05]   | `docker/access.rs`      | Keep      | Follows DESIGN; small duplications                            |
|  [06]   | `docker/context.rs`     | Keep      | Sound; no engine command reaches it                           |
|  [07]   | `docker/guest.rs`       | Keep      | Lima run as itself, as DESIGN rules                           |
|  [08]   | `docker/probe.rs`       | Keep      | Event-driven, no polling, matches DESIGN                      |
|  [09]   | `docker/registry.rs`    | Rebuild   | Hand HTTP read; unregistry's form removes the registry        |
|  [10]   | `docker/solve.rs`       | Rebuild   | No session, cache, or export; lists the whole image store     |
|  [11]   | `docker/sweep.rs`       | Keep      | Sound; one duplicated folder listing                          |
|  [12]   | `fetch.rs`              | Rebuild   | Hand redirect loop, unchecked tar paths, client per call      |
|  [13]   | `git.rs`                | Rebuild   | Logic deep and right; one 300-line function; no engine reader |
|  [14]   | `machine.rs`            | Rebuild   | Most baseline steps absent; shell text steps                  |
|  [15]   | `registry.rs`           | Keep      | Driver sends, planner judges, as ARCHITECTURE 02.1 rules      |
|  [16]   | `secrets.rs`            | Rebuild   | Hand client of a vendor API with a published spec             |
|  [17]   | `share.rs`              | Rebuild   | RustFS refused, Traefik both refused and served               |
|  [18]   | `share/postgres.rs`     | Rebuild   | Connection per step, SQLSTATE text, fixture acts mixed in     |
|  [19]   | `share/seaweedfs.rs`    | Rebuild   | Bucket options of 09.5 absent, RustFS unserved                |
|  [20]   | `share/traefik.rs`      | Delete    | Routers file is no share, it belongs to the proxy             |
|  [21]   | `share/valkey.rs`       | Keep      | Matches DESIGN; lossy rule mapping, misnamed `Call`           |
|  [22]   | `ssh.rs`                | Keep      | Sound mechanics; no engine command connects a machine yet     |
|  [23]   | `supervisor.rs`         | Rebuild   | `tend` trim misplaced, `Command` used as a word list          |
|  [24]   | `supervisor/launchd.rs` | Keep      | Matches DESIGN's exits and order                              |
|  [25]   | `supervisor/systemd.rs` | Keep      | Matches DESIGN; one contorted property decode                 |

Verdicts: keep 11, rebuild 13, delete 1. The crate holds no test of its own (`test = false`), and 44 trials under `live-tests/tests` read it.

Engine reach: `crates/cli` names `docker`, `share`, `supervisor`, `registry`, `secrets`, `locked`, and `tried` alone. `ssh`, `machine`, `git`, `docker::solve`, `docker::registry`, `docker::context`, and `docker::dialed` (1,140 lines) are reached by `live-tests` alone, so no engine command connects a machine, takes a snapshot, or builds an image.

## [02]-[FINDINGS]

### [02.1]-[CRATE]

- `lib.rs:11-32` — `locked` and `tried` are file-lock operations in `lib.rs`, which ARCHITECTURE 06.5 keeps for docs, modules, exports, and root shapes; their readers are `crates/cli` and `live-tests`
- `lib.rs:1` — no crate doc; ARCHITECTURE 06.5 places crate docs in `lib.rs`
- Crate-wide naming:
  - Every function is a past participle (`reached`, `dialed`, `observed`, `changed`, `carried`, `pulled`, `fixed`, `numbered`, `templated`, `tidied`), a forced convention the field uses nowhere
  - Verbs (`connect`, `observe`, `apply`) are the field's form
- Crate-wide — enums `Reach`, `On`, and `At` name one concept, where an act runs: `Reach` (`docker.rs:55`), `On` (`supervisor.rs:46`), and `At` (`error.rs:65`); DESIGN 17.1 calls the first an endpoint
- Crate-wide — `io::ErrorKind::NotFound` mapped to absence appears 16 times (`sweep.rs:33,57,68,128`, `supervisor.rs:225,282,322,347`, `fetch.rs:98`, `context.rs:33`, `docker/access.rs:32,37`, and more), each a hand copy of one rule
- Crate-wide — `zirbana_store::client()` builds a new HTTPS client, native root store included, at each call (`registry.rs:28`, `secrets.rs:38`, `machine.rs:40`, `docker/access.rs:39`, `docker/guest.rs:51`); `crates/store/src/exchange.rs:36` loads the roots each time
- Crate-wide — install script fetch written at `docker/access.rs:39`, `docker/guest.rs:53`, `machine.rs:40`

### [02.2]-[ERRORS]

- `error.rs:125-245` — one `DriverError` of 57 variants serves Docker, SSH, Git, SQL, Valkey, S3, HTTP, launchd, and files; a caller cannot tell from the type which driver failed
- `error.rs:125-245` — coined variant names no field uses: `Unanswered`, `Unreproduced`, `Misdigested`, `Ported`, `Nameless`, `Unkept`, `Keyless`, `Unsnapped`, `Dated`, `Unread`, `Modified`, `Sent`, `Answered`, `Headerless`, `Redirected`, `Unpacked`, `Options`
- `error.rs:139` — `Unanswered { subject: String }` stands for 13 distinct missing fields (`rg -c` over the crate), each with text for its subject
- `error.rs:75-102` — `Call` holds `Command { command: String }` and `Probe { port }`, and `share/valkey.rs:120-121` names a Valkey connection `Call::Probe`
- `error.rs:274-290` — Docker refusals classify by message text through `zirbana_planner::docker::{outdated, allocated}` (`crates/planner/src/docker.rs:219-230`), text deciding behavior; Docker's API gives no code for either
- `error.rs:284-287` — a `DriverError` boxed into `bollard::errors::Error::IOError` and downcast back, a round trip the custom transport forces
- `error.rs:106-122` — `Unbuilt` holds Git snapshot refusals and belongs with `git.rs`, its one producer

### [02.3]-[DOCKER]

- `docker.rs:107-141` — custom transport is the right form:
  - `bollard` 0.21.1 is the newest release (crates.io)
  - `connect_with_custom_transport` hands no `Host` and no version prefix (`bollard-0.21.1/src/docker.rs:704-731`)
  - `connect_with_ssh` starts the system `ssh` through `openssh` (`Cargo.toml:79-81` of `bollard`)
- `docker.rs:116-119` — `X-Registry-Auth` re-encoded from standard base64 to URL-safe, since `bollard-0.21.1/src/auth.rs:30` encodes `STANDARD`; correct, and a `bollard` defect the engine absorbs
- `docker.rs:120-130` — each request opens a connection:
  - On a machine each one starts `docker system dial-stdio` on a new exec channel (`ssh.rs:240-273`)
  - Plan inspecting N containers starts N remote processes (inferred cost)
- `docker.rs:63-68` — `Docker` derefs to `bollard::Docker`, exposing the whole client to every reader; ARCHITECTURE 06.4 keeps `bollard` inside `drivers`, and no `crates/cli` file calls through it today
- `docker.rs:279-377` — `changed` is a 100-line function of five closures holding executor decisions:
  - Route fallback with warnings (`:335-343`), undo on a failed upload (`:280-283`), Compose's recreate order (`:360-372`)
  - Compose v5 keeps these in its executor, and the planner names none of them
- `docker.rs:164` — `archived` takes a 5-tuple where `zirbana_catalog::Upload` holds path, uid, gid, and bytes
- `docker.rs:242-244`, `:292-294`, `docker/context.rs:53-54` — one upload at `/` built at each
- `docker.rs:228-246` — `written` stages `<path>.staged` and runs `mv -f` by exec, which fails in an image with no `mv` (inferred: distroless images)
- `docker.rs:234`, `docker/context.rs:77`, `docker/probe.rs:53` — one command line rendering repeated
- `docker.rs:152` — `spelled` drops a platform's variant (`arm64/v8`), so a variant platform pulls as its bare architecture
- `docker/solve.rs:109-116` — every solve lists the whole image store with manifests to check each base's platform; `bollard` 0.21.1's `inspect_image` takes no options (`bollard-0.21.1/src/image.rs:177`) though `bollard-stubs` defines `InspectImageOptions { manifests, platform }` (`query_parameters.rs:2813`)
- `docker/solve.rs:126-132` — LLB built by hand: one `FileOp` writing `/Dockerfile` and its digest; correct, and the Dockerfile text it carries is the part Railpack replaces with LLB
- `docker/solve.rs:59-70` — `Connection` wraps `http2::SendRequest` as a `tower` service; small and needed, since `tonic`'s `transport` feature is off (`Cargo.toml:110` of the workspace)
- `docker/solve.rs:176-189` — `Control.Status` is read only as a liveness signal; vertexes, logs, and warnings are dropped, so a person sees no build output
- `docker/solve.rs:133-141` — exporter is `moby` alone, no `cache_exports` or `cache_imports`, and no `Session`
- `docker/registry.rs:69-80` — tunnelled registry manifest read by hand over a TCP stream and HTTP/1:
  - Push answers carry no digest in `bollard-stubs`' `PushImageInfo` (`models.rs:6251-6264`), so the read stands while the registry stands
- `docker/registry.rs:28` — `WITHIN` of 30 seconds duplicates the limit `registry.rs:27` and `fetch.rs:55` each state again
- `docker/access.rs:24-35` — `systemctl cat` exit codes decide unit presence, as DESIGN 17.3 states
- `docker/context.rs:41` — log driver `"none"` as text, `bollard-stubs`' model types it as text
- `docker/guest.rs:43-48` — Lima pin per architecture as a `cfg_select!` constant, the place DESIGN 17.4 names
- `docker/probe.rs:37` — `since` written as `<seconds>.<nanos>`, Docker's events form
- `docker/sweep.rs:66-72` and `supervisor.rs:344-351` — one folder listing written twice, one keeping `FileType` and one `Metadata`
- `docker/sweep.rs:73-89` — container listings deduplicated through a `BTreeMap` keyed by id, then turned back into a list

### [02.4]-[TRANSPORTS]

- `fetch.rs:64-69` — redirects followed by a hand loop of 10; `tower-http`'s `FollowRedirect` (0.7.1, crates.io) is the crate form, and no lock row holds it
- `fetch.rs:85` — regular tar entries are written at `root.join(path)` with no check of `..` or an absolute path, bypassing `tar`'s `unpack_in` guard; the pinned SHA-256 alone protects it
- `fetch.rs:38-52` — `exchanged` bounds no time, each caller wrapping it in its own `timeout`
- `ssh.rs:37-39` — `STAGED` shell line stages, counts, syncs, and renames a file; SFTP cannot raise through `sudo`, so the exec form DESIGN 16.2 rules is sound
- `ssh.rs:205-214` and `supervisor.rs:374-378` — octal mode, byte count, and `STAGED` arguments built twice
- `ssh.rs:184-194` and `supervisor.rs:437-441` — exit-status check written twice
- `ssh.rs:216-238` — forward refusal told apart from a held port by a probe `channel_open_direct_tcpip`, DESIGN 17.5's rule
- `ssh.rs:96-102` — panics of earlier relays resumed only when a later forwarded channel opens
- `ssh.rs:44-48` — `Ran { out, err, status }` restates `std::process::Output` with a `u32` status
- `ssh.rs:133` — port 22 fixed, as DESIGN 17.5 states
- `git.rs:83-388` — `snapshot` is one 300-line function holding nine nested functions, `children` nested twice (`:249`); nesting past 3 at `:183-229` and `:403-411` (inferred count)
- `git.rs:88` — `stated` reports a tree and a link entry as `Entered::Blob`; `Entered` is a coined name for a tree entry
- `git.rs:306-326` — anonymous reach of a submodule remote found by `git ls-remote` under a credential helper that writes a file when asked:
  - `gix` asks through `with_credentials`, but its HTTP transports need `curl` or `reqwest`, the latter refused at `.cargo/deny.toml:85`
- `git.rs:390-445` — `git daemon --inetd` per connection and the drawn port, DESIGN 23.5's rules
- `registry.rs:25-82` — Bearer and Basic flow sent by the driver and judged by `zirbana_planner::docker::registry::answered`; `oci-client` (0.18.0) does the same over `reqwest`, which the bans refuse
- `secrets.rs:26-47` — Doppler download by hand; Doppler publishes an OpenAPI description, and how vendor APIs are reached is being settled
- `secrets.rs:18-22` — `Downloaded.names` is a text-keyed map beside one typed field

### [02.5]-[MACHINE]

- `machine.rs:34-53` — four steps (`Docker`, `Start`, `Group`, `Git`), where DESIGN 16.3 adds the store filesystem, `xfsprogs`, the tailnet join, the `tend` system timer, and the engine's Linux binary
- `machine.rs:35` — Git install as one shell line choosing `apt-get` or `dnf`, a choice the planner never sees
- `machine.rs:17-31` — baseline read as four shell lines whose text the planner parses
- `machine.rs:40` — install script downloaded at every Docker step, where the local path keeps `lib/install.sh` with its receipt

### [02.6]-[SHARES]

- `share.rs:28-39` — `TryFrom<Member>` refuses RustFS, which DESIGN 09.1 lists as a member taking every call SeaweedFS takes
- `share.rs:25`, `share.rs:36` — `Procedure::Traefik` exists while `TryFrom` refuses `Member::Traefik`; `crates/cli/src/commands/up.rs:123-124` builds it apart
- `share.rs:55-86` — private `Instance` wraps `zirbana_store::Instance` under the same name; `share.rs:48` `Steps` shares its name with `zirbana_planner::docker::Steps`
- `share/postgres.rs:315-361` — each step opens and closes its own connection, so one carry of N steps holds N logins
- `share/postgres.rs:99-102` — SQLSTATE `"08P01"` compared as text to tell a refused login
- `share/postgres.rs:73-81` — free space and `nofile` read by `COPY FROM PROGRAM` inside the server:
  - `nofile` is the server backend's hard limit, where DESIGN 07.4 sizes `max_client_conn` by the pooler's (inferred equal under one Docker default)
- `share/postgres.rs:365-413` — `templated`, `fixed`, and `numbered` are fixture acts of DESIGN 21.3 inside the share procedure, each repeating admin connect and close
- `share/postgres.rs:415-429` — structure folder walk by `ignore` with `standard_filters(false)`, a file read inside a share module
- `share/postgres.rs:61-68` — `Address` holds ports and a password, no address
- `share/valkey.rs:31-51` and `:74-91` — hand mappings both ways between `redis::acl::Rule` and `zirbana_planner::share::Rule`, which ARCHITECTURE 06.4's direction rule requires
- `share/valkey.rs:48` — `NoCommands`, `AddPass`, `RemovePass`, `RemoveHashedPass`, `ResetPass`, `ResetKeys`, `ResetChannels`, and `Reset` of `redis-2.0.0-rc.4/src/commands/acl.rs` fall into `Other` text
- `share/valkey.rs:53`, `:100` — port and admin lookup written twice
- `share/seaweedfs.rs:119-123` — S3 and IAM client named `Server`
- `share/seaweedfs.rs:154-166` — IAM as presigned form `POST` with a signed `content-md5`, DESIGN 09.4's rule; `aws-sdk-iam` needs `time`, which the bans refuse
- `share/traefik.rs:14-20` — the routers file sits at `zirbana_catalog::BUCKETS`, a name for a proxy file

### [02.7]-[SUPERVISORS]

- `supervisor.rs:240-309` — `held` and `tidied` trim engine copies, Git snapshot folders, roots, and logs, which no supervisor holds; `held` reads `gix` config to judge snapshot folders
- `supervisor.rs:390-415` — a `tokio::process::Command` is built and then read back as a word list to send over SSH, so anything set on it beside program and arguments is lost on a machine
- `supervisor.rs:392-398` — `sudo -n` chosen by whether stdin is a terminal, a second raise rule beside `ssh::RAISED`
- `supervisor.rs:147-181` — program lookup along `PATH` by `rustix::fs::access` here and by a shell loop on a machine
- `supervisor/systemd.rs:38-67` — `LimitNOFILE` decoded by building a JSON object from `key=value` lines; `systemctl show --value` prints the value alone
- `supervisor/systemd.rs:101-108` — timer state read by a `systemctl` run per state where one `show` of `ActiveState` and `UnitFileState` serves
- `supervisor/launchd.rs:43-54` — `bootout` retried on exits 0 and 36 within `ExitTimeOut`, DESIGN 19.4's rule
- `supervisor/launchd.rs:87-96` — domain written as text from the console owner, DESIGN 19.2's rule

## [03]-[PEERS]

Designs this scope takes, each with its source:

| [INDEX] | [PEER_DESIGN]                                             | [SOURCE]                                     |
| :-----: | :-------------------------------------------------------- | :------------------------------------------- |
|  [01]   | Observed state, reconcile, executor split                 | `peers-compute.md` [02], Compose             |
|  [02]   | Missing layers pushed over SSH into the target's store    | `peers-compute.md` [05], unregistry          |
|  [03]   | LLB written directly from a plan of steps                 | `peers-compute.md` [05], Railpack            |
|  [04]   | Served session with `Auth` for caches and secrets         | `peers-compute.md` [05], `buildkit-client`   |
|  [05]   | Register of every file and unit written                   | `peers-compute.md` [01], system-manager      |
|  [06]   | Confirmed activation, rollback on lost SSH                | `peers-compute.md` [01], deploy-rs           |
|  [07]   | Facts, validation, install, upgrade as phases             | `peers-compute.md` [03], k0sctl              |
|  [08]   | Unit diff into stop, start, restart, reload sets          | `peers-compute.md` [01], NixOS               |
|  [09]   | Typed systemd reads over D-Bus by `systemd-stdio-bridge`  | `peers-work.md` [03.3], `zbus_systemd`       |
|  [10]   | Ready check on an output line, adoption of a process      | `peers-work.md` [03.3], pitchfork            |
|  [11]   | Field checklist of one block rendered to both supervisors | `peers-work.md` [03.3], Homebrew             |
|  [12]   | VMM linked in process, trial before ruling                | `peers-compute.md` [04], libkrun             |
|  [13]   | Tailnet node in process, once out of preview              | `peers-compute.md` [06], `tailscale-rs`      |
|  [14]   | Per-act record at the protocol layer                      | `peers-compute.md` [06], Warpgate            |
|  [15]   | Declarative roles, `CONNECT` revoked on each database     | `peers-stores.md` [01.1], CloudNativePG      |
|  [16]   | IAM and lifecycle calls read in a Rust S3 server          | `peers-stores.md` [04.1], RustFS             |
|  [17]   | Warm pools, `Retain` end, dormancy before deletion        | `peers-work.md` [04.3], agent-sandbox, Coder |
|  [18]   | Record MAC, key groups, leases                            | `peers-network.md` [06.3], SOPS, OpenBao     |

File each design changes:

| [INDEX] | [PEER_DESIGN]                                             | [CHANGES]                               |
| :-----: | :-------------------------------------------------------- | :-------------------------------------- |
|  [01]   | Observed state, reconcile, executor split                 | `docker.rs` `changed`                   |
|  [02]   | Missing layers pushed over SSH into the target's store    | `docker/registry.rs`, `docker/solve.rs` |
|  [03]   | LLB written directly from a plan of steps                 | `docker/solve.rs`                       |
|  [04]   | Served session with `Auth` for caches and secrets         | `docker/solve.rs`                       |
|  [05]   | Register of every file and unit written                   | `machine.rs`, `supervisor.rs`           |
|  [06]   | Confirmed activation, rollback on lost SSH                | `machine.rs`                            |
|  [07]   | Facts, validation, install, upgrade as phases             | `machine.rs`                            |
|  [08]   | Unit diff into stop, start, restart, reload sets          | `supervisor/systemd.rs`                 |
|  [09]   | Typed systemd reads over D-Bus by `systemd-stdio-bridge`  | `supervisor/systemd.rs`                 |
|  [10]   | Ready check on an output line, adoption of a process      | `supervisor.rs` `answered`              |
|  [11]   | Field checklist of one block rendered to both supervisors | `supervisor.rs`                         |
|  [12]   | VMM linked in process, trial before ruling                | `docker/guest.rs`                       |
|  [13]   | Tailnet node in process, once out of preview              | `ssh.rs`                                |
|  [14]   | Per-act record at the protocol layer                      | `ssh.rs`                                |
|  [15]   | Declarative roles, `CONNECT` revoked on each database     | `share/postgres.rs`                     |
|  [16]   | IAM and lifecycle calls read in a Rust S3 server          | `share/seaweedfs.rs`                    |
|  [17]   | Warm pools, `Retain` end, dormancy before deletion        | `docker/sweep.rs`                       |
|  [18]   | Record MAC, key groups, leases                            | `secrets.rs`                            |

## [04]-[GAPS]

What DESIGN promises and the scope lacks:
- 09.5 bucket options (versioning, CORS, lifecycle, lock) are set nowhere: no file of `crates` holds a versioning or CORS call
- 09.1 RustFS shares fail at `share.rs:36`
- 23.5 `type=gha` cache entries, registry caches, secrets, and the `Control.Session` serving `Auth` are absent from `docker/solve.rs`
- 23.7 export from a machine's solve to the tunnelled registry is absent: `docker/solve.rs:140` names `moby` alone
- 16.3 store filesystem, `xfsprogs`, tailnet join, `tend` system timer, and the engine binary copy are absent from `machine.rs`
- 16.4 and ARCHITECTURE 02.2 row 11: no `cluster` driver and no `kube` dependency
- ARCHITECTURE 02.2 row 05: no `network` driver for `tailscaled`
- 19.6 certificate renewal by ACME Renewal Information on machines is absent
- 18.6 and 20.2 acts through the engine (`connect`, `exec`, `logs`) hold no driver call
- 25.3 to 25.6 backup, restore, and transfer drive no tool from this crate
- Builds, snapshots, machines, and the tunnelled registry exist here and no engine command reaches them (section 01)

## [05]-[JUDGMENT]

Sound base to rebuild in place, not to rewrite whole. The mechanics are deep and checked against real systems by 44 trials: the custom transport and its auth fix, `dial-stdio` streams, remote forwards with held-port detection, staged writes through one root wrapper, the event-driven start gate and probe helper, the `gix` snapshot with its submodule and LFS refusals, ACL, SQL, and presigned IAM procedures, and launchd and systemd steps at DESIGN's exit codes. No crate on crates.io replaces any of them within the bans: `bollard` 0.21.1 is newest, `oci-client` and `aws-sdk-iam` fail the bans, and SFTP cannot raise. Rebuild work is structural and additive: one error per driver with field names, verbs for functions, one endpoint type for `Reach`, `On`, and `At`, the `tend` trim moved to its owner, Traefik out of `share`, executor decisions out of `docker.rs`, and the gaps of section 04. The largest risk is wiring: machines, snapshots, and builds exist only under `live-tests`, so their first engine use will meet faults no trial reached.
