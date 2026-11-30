# [DESTINATION_MAP]

Destination of every file under `crates/`, `tests/`, `live-tests/`, and `xtask/` for C2's move, each new crate's concern and edges, and the order C2 moves crates in. C2 deletes this note when it lands.

## [01]-[CRATES]

Crates C2 builds, each at `crates/<category>/<crate>` with no `src/`, its error enum in `lib.rs` (`main.rs` for `cli`):

| [INDEX] | [CRATE]                     | [HOLDS]                                         | [READS]                                                |
| :-----: | :-------------------------- | :---------------------------------------------- | :----------------------------------------------------- |
|  [01]   | `interface/document`        | Shapes, members, bases, vendor options          | None                                                   |
|  [02]   | `interface/codegen`         | Description decode, writers                     | `document`                                             |
|  [03]   | `reconciliation/plan`       | Resolution, placement, connection, folders      | `document`                                             |
|  [04]   | `hosts/ssh`                 | Connection, exec, staged writes, forwards       | `document`                                             |
|  [05]   | `reconciliation/state`      | Records, file form, bucket form, locks, sealing | `document`, `plan`                                     |
|  [06]   | `containers/docker`         | Endpoints, containers, files, guest, sweep      | `document`, `plan`, `ssh`                              |
|  [07]   | `containers/image`          | Snapshot, closures, recipes, solve, pulls       | `document`, `plan`, `ssh`, `docker`                    |
|  [08]   | `hosts/machine`             | Baseline                                        | `document`, `plan`, `ssh`, `docker`                    |
|  [09]   | `hosts/supervisor`          | Daemons, probes, trims, housekeeping timer      | `document`, `plan`, `ssh`                              |
|  [10]   | `reconciliation/shares`     | Share procedures of each member                 | `document`, `plan`, `worker`                           |
|  [11]   | `integrations/vendors`      | Doppler and Cloudflare calls                    | `document`                                             |
|  [12]   | `reconciliation/deployment` | Plan assembly, walk, bootstrap, commands        | `document`, `plan`, `state`, `codegen`, systems        |
|  [13]   | `interface/session`         | Serve, attach, run labels                       | `document`, `plan`, `deployment`                       |
|  [14]   | `interface/cli`             | Arguments, `emit`, exit codes                   | `document`, `plan`, `codegen`, `deployment`, `session` |
|  [15]   | `background-work/worker`    | Core, stores, decisions, messages, migrations   | None                                                   |

- Systems `deployment` reads are `ssh`, `docker`, `image`, `machine`, `supervisor`, `shares`, and `vendors`
- `kubernetes`, `relay`, `gateway`, `worker-c`, and `clients/<vendor>` hold no current code, so C2 makes no folder for them
- `xtask` reads `document` and `codegen`; `zirbana-testing-engine` reads `zirbana-testing`, `document`, `plan`, and the engine binary

## [02]-[SOURCE]

Each table lists one old crate by its path under `crates/`, destinations under `crates/`, and the suite holding its cases as `<suite>: <module>` under `tests/<category>/<suite>`. Fates are `Moves` (whole), `Splits` (parts listed below the table), and `Deleted` (replacement named).

### [02.1]-[TYPES]

| [INDEX] | [CURRENT]               | [FATE]  | [DESTINATION]                          | [TESTS]              |
| :-----: | :---------------------- | :------ | :------------------------------------- | :------------------- |
|  [01]   | `types/Cargo.toml`      | Deleted | Rows join `document`, `base64` `image` | -                    |
|  [02]   | `types/src/lib.rs`      | Deleted | `pub use` rows of `document/lib.rs`    | -                    |
|  [03]   | `types/src/category.rs` | Moves   | `interface/document/category.rs`       | `document: vendors`  |
|  [04]   | `types/src/host.rs`     | Moves   | `interface/document/host.rs`           | `document: local`    |
|  [05]   | `types/src/identity.rs` | Splits  | Parts below                            | `document: identity` |
|  [06]   | `types/src/keep.rs`     | Moves   | `interface/document/keep.rs`           | `document: keep`     |
|  [07]   | `types/src/measure.rs`  | Moves   | `interface/document/measure.rs`        | `document: decode`   |
|  [08]   | `types/src/refusal.rs`  | Moves   | `interface/document/refusal.rs`        | `document: decode`   |
|  [09]   | `types/src/registry.rs` | Splits  | Parts below                            | `image: registry`    |
|  [10]   | `types/src/role.rs`     | Moves   | `interface/document/role.rs`           | `codegen: builders`  |
|  [11]   | `types/src/secret.rs`   | Moves   | `interface/document/secret.rs`         | `plan: secrets`      |
|  [12]   | `types/src/tagged.rs`   | Moves   | `interface/document/tagged.rs`         | `document: decode`   |

Parts:
- `types/src/identity.rs`:
  - `Name`, `Domain`, `Host`, `Key`, `Folder`, `VariableName`, `ContainerVariable` and their validators -> `interface/document/names.rs`
  - `text!`, `LABEL_LENGTH`, `DOMAIN_LENGTH`, `PYTHON_KEYWORDS`, `labelled`, `doubled`, `dotted`, both patterns, `literal!` -> `names.rs`
  - `Kind`, `Id`, `field!`, `ZoneId`, `ProcessReference`, `Owner`, `Thing`, `reserved`, `LOCAL` -> `interface/document/identity.rs`
  - `Part` -> `interface/document/category.rs`, beside `From<Part> for Category`
  - `EngineRole`, `ENGINE_ROLE_SUFFIX`, `engine_role`, `suffix` -> `interface/document/members/postgres.rs`
- `types/src/registry.rs`:
  - `Registry`, `registered`, `From<&Reference> for Registry`, `HUB_KEY` -> `interface/document/registry.rs`
  - `DOCKER_AUTH_CONFIG` -> `interface/document/registry.rs`, the variable name `cli` reads as an argument
  - `Credential`, `AuthConfig` with its `FromStr` -> `containers/image/registry.rs`
  - `Unpaired`, `AuthConfigError` -> variants of `ImageError` in `containers/image/lib.rs`

### [02.2]-[DOCUMENT]

| [INDEX] | [CURRENT]                     | [FATE] | [DESTINATION]                       | [TESTS]                  |
| :-----: | :---------------------------- | :----- | :---------------------------------- | :----------------------- |
|  [01]   | `document/Cargo.toml`         | Moves  | `interface/document/Cargo.toml`     | -                        |
|  [02]   | `document/src/lib.rs`         | Moves  | `interface/document/lib.rs`         | `document: decode`       |
|  [03]   | `document/src/app.rs`         | Moves  | `interface/document/app.rs`         | `document: apps`         |
|  [04]   | `document/src/environment.rs` | Moves  | `interface/document/environment.rs` | `document: environments` |
|  [05]   | `document/src/local.rs`       | Moves  | `interface/document/local.rs`       | `document: local`        |
|  [06]   | `document/src/request.rs`     | Moves  | `interface/document/request.rs`     | `document: members`      |
|  [07]   | `document/src/slots.rs`       | Splits | Parts below                         | `document: vendors`      |

Parts:
- `document/src/slots.rs`:
  - `Network`, `Capacity`, `Zone`, `Bucket`, `stored`, `broken` -> `interface/document/slots.rs`
  - `Member` -> one enum with `catalog`'s `Member` in `interface/document/members.rs`, see [02.3]

### [02.3]-[CATALOG]

| [INDEX] | [CURRENT]                         | [FATE]  | [DESTINATION]                                    | [TESTS]                  |
| :-----: | :-------------------------------- | :------ | :----------------------------------------------- | :----------------------- |
|  [01]   | `catalog/Cargo.toml`              | Deleted | Rows join `document` and `image` by reader       | -                        |
|  [02]   | `catalog/src/lib.rs`              | Splits  | Parts below                                      | `plan: instances`        |
|  [03]   | `catalog/src/postgres.rs`         | Moves   | `interface/document/members/postgres.rs`         | `document: members`      |
|  [04]   | `catalog/src/postgres.Dockerfile` | Moves   | `interface/document/members/postgres.Dockerfile` | `image: member::docker`  |
|  [05]   | `catalog/src/valkey.rs`           | Moves   | `interface/document/members/valkey.rs`           | `shares: valkey::docker` |
|  [06]   | `catalog/src/seaweedfs.rs`        | Moves   | `interface/document/members/seaweedfs.rs`        | `shares: seaweedfs`      |
|  [07]   | `catalog/src/traefik.rs`          | Moves   | `interface/document/members/traefik.rs`          | `shares: traefik`        |
|  [08]   | `catalog/src/bases.rs`            | Splits  | Parts below                                      | `image: bases`           |
|  [09]   | `catalog/src/bases/closure.rs`    | Moves   | `containers/image/closure.rs`                    | `image: bases`           |
|  [10]   | `catalog/src/bases/recipe.rs`     | Moves   | `containers/image/recipe.rs`                     | `image: bases`           |
|  [11]   | `catalog/src/bases/node.rs`       | Moves   | `containers/image/closure/node.rs`               | `image: bases`           |
|  [12]   | `catalog/src/bases/python.rs`     | Moves   | `containers/image/closure/python.rs`             | `image: bases::docker`   |
|  [13]   | `catalog/src/bases/dotnet.rs`     | Moves   | `containers/image/closure/dotnet.rs`             | `image: bases::docker`   |
|  [14]   | `catalog/src/bases/rust.rs`       | Moves   | `containers/image/closure/rust.rs`               | `image: bases`           |

Parts:
- `catalog/src/lib.rs`:
  - `Member` -> `interface/document/members.rs`, one enum with the stated `Member` of `slots.rs`
  - `Member`'s `Rustfs` keeps `slots.rs`'s builder role, and each other variant takes `#[serde(skip_deserializing)]`
  - `Property`, `Widening`, `Use`, `Reach`, `Interface`, `Pin`, `Built`, `Digests` -> `interface/document/members.rs`
  - `MachineForm`, `Upload`, `secret`, `interface`, `ports`, `digest`, `pin`, `major`, `tagged`, `instance`, `form` -> `members.rs`
  - `Unit` -> `Service` in `members.rs`, Compose's word for one container of a project
  - `Machine` -> deleted, its one field `NEVec<Service>` in its place
  - `RUSTFS` -> `interface/document/members/rustfs.rs`, `ZITADEL` -> `interface/document/members/zitadel.rs`
- `catalog/src/bases.rs`:
  - `SOURCE`, `SOURCE_DATE_EPOCH`, `Base`, `Package`, `Dotnet`, `Crate`, `Files` -> `interface/document/bases.rs`
  - `folder` -> `Base::folder` in `interface/document/bases.rs`, as `app.rs` exports a `folder` of its own
  - `REPO`, `Build`, `Dockerfile`, `dockerfile`, `rebuild` -> `containers/image/recipe.rs`
  - `DEBIAN` -> `containers/image/closure.rs`

### [02.4]-[PROVIDERS]

| [INDEX] | [CURRENT]                       | [FATE]  | [DESTINATION]                                | [TESTS]             |
| :-----: | :------------------------------ | :------ | :------------------------------------------- | :------------------ |
|  [01]   | `providers/Cargo.toml`          | Deleted | Rows already in `document`                   | -                   |
|  [02]   | `providers/src/lib.rs`          | Moves   | `interface/document/vendors.rs`              | `plan: instances`   |
|  [03]   | `providers/src/backblaze.rs`    | Moves   | `interface/document/vendors/backblaze.rs`    | `document: vendors` |
|  [04]   | `providers/src/cloudflare.rs`   | Splits  | Parts below                                  | `document: vendors` |
|  [05]   | `providers/src/digitalocean.rs` | Moves   | `interface/document/vendors/digitalocean.rs` | `document: vendors` |
|  [06]   | `providers/src/doppler.rs`      | Moves   | `interface/document/vendors/doppler.rs`      | `cli: plan`         |
|  [07]   | `providers/src/tailscale.rs`    | Moves   | `interface/document/vendors/tailscale.rs`    | `plan: secrets`     |

Parts:
- `providers/src/cloudflare.rs`:
  - `TOKEN`, `CREDENTIAL`, `Zone`, `R2` -> `interface/document/vendors/cloudflare.rs`
  - `API`, `REGION`, `endpoint` -> `integrations/vendors/cloudflare.rs`, read by the bootstrap of `deployment`
- Vendor modules of `document` stay `pub mod` namespaces under the root `pub use`, as `cloudflare::Zone` and `slots`' `Zone` share a name

### [02.5]-[RESOLVER]

| [INDEX] | [CURRENT]                   | [FATE]  | [DESTINATION]                       | [TESTS]            |
| :-----: | :-------------------------- | :------ | :---------------------------------- | :----------------- |
|  [01]   | `resolver/Cargo.toml`       | Deleted | Rows join `plan`                    | -                  |
|  [02]   | `resolver/src/lib.rs`       | Moves   | `reconciliation/plan/resolution.rs` | `plan: resolution` |
|  [03]   | `resolver/src/instances.rs` | Moves   | `reconciliation/plan/instances.rs`  | `plan: instances`  |
|  [04]   | `resolver/src/keep.rs`      | Moves   | `reconciliation/plan/keep.rs`       | `plan: keep`       |
|  [05]   | `resolver/src/placement.rs` | Moves   | `reconciliation/plan/placement.rs`  | `plan: placement`  |
|  [06]   | `resolver/src/processes.rs` | Moves   | `reconciliation/plan/processes.rs`  | `plan: placement`  |
|  [07]   | `resolver/src/secrets.rs`   | Moves   | `reconciliation/plan/secrets.rs`    | `plan: secrets`    |
|  [08]   | `resolver/src/shares.rs`    | Moves   | `reconciliation/plan/shares.rs`     | `plan: homes`      |

### [02.6]-[STORE]

| [INDEX] | [CURRENT]               | [FATE]  | [DESTINATION]                     | [TESTS]                            |
| :-----: | :---------------------- | :------ | :-------------------------------- | :--------------------------------- |
|  [01]   | `store/Cargo.toml`      | Moves   | `reconciliation/state/Cargo.toml` | -                                  |
|  [02]   | `store/src/lib.rs`      | Moves   | `reconciliation/state/lib.rs`     | -                                  |
|  [03]   | `store/src/bucket.rs`   | Splits  | Parts below                       | `state: bucket`, `bucket::account` |
|  [04]   | `store/src/error.rs`    | Splits  | Parts below                       | `state: file`                      |
|  [05]   | `store/src/exchange.rs` | Deleted | `reqwest` at each reader          | -                                  |
|  [06]   | `store/src/file.rs`     | Splits  | Parts below                       | `state: file`                      |
|  [07]   | `store/src/record.rs`   | Moves   | `reconciliation/state/record.rs`  | `state: record`, `docker: ports`   |

Parts:
- `store/src/bucket.rs`:
  - `Unit`, its `FromStr`, `ACCOUNT` -> `StateUnit` in `reconciliation/plan/address.rs`, as `plan`'s `Address` holds it
  - `Kept`, `Holder`, `Lock`, `Store`, `SILENCE`, `object`, `bucket`, `reached`, `checked`, `locked` -> `reconciliation/state/bucket.rs`
  - `released`, `unlocked`, `sealed`, `opened`, `listed`, `sent`, `answered`, `tagged`, `holding`, `claimed`, `removed`, `got` -> `bucket.rs`
  - `r2` with `Answer`, `Problem`, `Identified`, `called` -> `reconciliation/deployment/bootstrap.rs`, handing `state` a bucket
- `store/src/error.rs`:
  - `Stored`, `lost`, `StoreError`'s `Lost`, `Unread`, `Held`, `Changed`, `Unconditional`, `Untagged` -> `StateError` in `state/lib.rs`
  - `StoreError`'s `Answered`, `Exchanged`, `Bucket`, `Unicode`, `Listing`, `Sealed`, `Seal`, `Io` -> `StateError`
  - `Token`, `Called`, `Cloudflare`, `Undecoded`, `Accounts` -> `DeploymentError` in `reconciliation/deployment/lib.rs`
- `store/src/file.rs`:
  - `files`, `updated`, `created` -> `reconciliation/state/file.rs`
  - `written` -> deleted: `updated`, `docker`, `supervisor`, and `machine` each call `tempfile`'s `NamedTempFile::persist`
- `store/src/record.rs`: `ported` stays in `state` through C2, and D09 moves port draws to `docker`, as PLAN's D07 line states

### [02.7]-[EXECUTOR]

| [INDEX] | [CURRENT]             | [FATE]  | [DESTINATION]                       | [TESTS]            |
| :-----: | :-------------------- | :------ | :---------------------------------- | :----------------- |
|  [01]   | `executor/Cargo.toml` | Deleted | Rows join `deployment`              | -                  |
|  [02]   | `executor/src/lib.rs` | Moves   | `reconciliation/deployment/walk.rs` | `deployment: walk` |

### [02.8]-[DRIVERS]

| [INDEX] | [CURRENT]                           | [FATE]  | [DESTINATION]                           | [TESTS]                                  |
| :-----: | :---------------------------------- | :------ | :-------------------------------------- | :--------------------------------------- |
|  [01]   | `drivers/Cargo.toml`                | Deleted | Rows join each crate by reader          | -                                        |
|  [02]   | `drivers/src/lib.rs`                | Deleted | `fs_err`'s `File::lock` and `try_lock`  | -                                        |
|  [03]   | `drivers/src/error.rs`              | Splits  | Parts below                             | -                                        |
|  [04]   | `drivers/src/docker.rs`             | Splits  | Parts below                             | `docker: observation::docker`            |
|  [05]   | `drivers/src/docker/access.rs`      | Moves   | `containers/docker/access.rs`           | `docker: access::lima`, `access::inside` |
|  [06]   | `drivers/src/docker/context.rs`     | Moves   | `containers/image/closure.rs`           | `image: bases::docker`                   |
|  [07]   | `drivers/src/docker/guest.rs`       | Moves   | `containers/docker/guest.rs`            | `docker: guest`, `guest::lima`           |
|  [08]   | `drivers/src/docker/probe.rs`       | Moves   | `containers/docker/probe.rs`            | `docker: probe::docker`                  |
|  [09]   | `drivers/src/docker/registry.rs`    | Moves   | `containers/image/registry.rs`          | `image: registry::remote`                |
|  [10]   | `drivers/src/docker/solve.rs`       | Moves   | `containers/image/solve.rs`             | `image: solve::docker`, `solve::remote`  |
|  [11]   | `drivers/src/docker/sweep.rs`       | Splits  | Parts below                             | `docker: sweep`, `deadline::docker`      |
|  [12]   | `drivers/src/fetch.rs`              | Splits  | Parts below                             | `docker: guest::macos`                   |
|  [13]   | `drivers/src/git.rs`                | Moves   | `containers/image/snapshot.rs`          | `image: snapshot`                        |
|  [14]   | `drivers/src/machine.rs`            | Moves   | `hosts/machine/baseline.rs`             | `machine: baseline::lima`                |
|  [15]   | `drivers/src/registry.rs`           | Moves   | `containers/image/registry/manifest.rs` | `image: registry`, `registry::account`   |
|  [16]   | `drivers/src/secrets.rs`            | Moves   | `integrations/vendors/doppler.rs`       | `vendors: secrets::account`              |
|  [17]   | `drivers/src/share.rs`              | Splits  | Parts below                             | `shares: postgres::docker`               |
|  [18]   | `drivers/src/share/postgres.rs`     | Splits  | Parts below                             | `shares: postgres::docker`               |
|  [19]   | `drivers/src/share/seaweedfs.rs`    | Moves   | `reconciliation/shares/seaweedfs.rs`    | `shares: seaweedfs::docker`              |
|  [20]   | `drivers/src/share/traefik.rs`      | Deleted | `docker/file.rs` reads and writes       | `shares: traefik`                        |
|  [21]   | `drivers/src/share/valkey.rs`       | Moves   | `reconciliation/shares/valkey.rs`       | `shares: valkey::docker`                 |
|  [22]   | `drivers/src/ssh.rs`                | Splits  | Parts below                             | `ssh: connection::lima`                  |
|  [23]   | `drivers/src/supervisor.rs`         | Splits  | Parts below                             | `supervisor: launchd::macos`             |
|  [24]   | `drivers/src/supervisor/launchd.rs` | Moves   | `hosts/supervisor/launchd.rs`           | `supervisor: launchd::macos`             |
|  [25]   | `drivers/src/supervisor/systemd.rs` | Moves   | `hosts/supervisor/systemd.rs`           | `supervisor: systemd::inside`            |

Parts:
- `drivers/src/lib.rs`: `locked`, `tried`, `opened` -> deleted, each caller in `deployment` and `session` locking a file `plan`'s folder layout names
- `drivers/src/error.rs`, each variant to the error enum of the crate raising it:
  - `DockerError`: `Docker`, `Outdated`, `Allocated`, `Unanswered`, `Ported`, `Nameless`, `Unreached`, `Stopped`, `Denied`, `Unready`
  - `DockerError`: `Unrun`, `Exited`, `Signalled`, `Stalled`, `Unread`, `Redirected`, `Mismatch`, `Unpacked`, `Sent`, `Answered`, `Path`, `Io`
  - `DockerError`: the `Unready` enum, `STARTS`, `classified`, `exited`, `ended`, `From<bollard::errors::Error>`
  - `ImageError`: `Registry`, `Moved`, `Unreproduced`, `Misdigested`, `Unsolved`, `Unsnapped`, `Git`, `Dated`, `Request`, `Connect`
  - `ImageError`: `Exchange`, `Answered`, `Stalled`, `Undecoded`, `Headerless`, `Sent`, `Unrun`, `Exited`, `Modified`, `Io`, `Unbuilt`
  - `ImageError`: `unsnapped`, `answered`, `registry`
  - `SshError`: `HostKey`, `Login`, `Forward`, `Unended`, `Ssh`, `Exited`, `Signalled`, `Stalled`, `Unforwarded`, `At`, `From<russh::Error>`
  - `SupervisorError`: `Missed`, `Unrun`, `Exited`, `Signalled`, `Undigested`, `Connect`, `Channel`, `Request`, `Exchange`
  - `SupervisorError`: `Answered`, `Stalled`, `Undecoded`, `Modified`, `Io`
  - `MachineError`: `Exited`, `Mismatch`, `Answered`, and the download failure of `docker` it holds
  - `SharesError`: `Options`, `Unkept`, `Keyless`, `Unshared`, `Version`, `Work`, `Postgres`, `Valkey`, `Bucket`, `Text`, `Folder`
  - `SharesError`: `Connect`, `Request`, `Sent`, `Answered`, `Stalled`, `Undecoded`, `Unparsed`
  - `VendorsError`: `Token`, `Request`, `Sent`, `Answered`, `Undecoded`
  - `Call` -> each variant to the error of its owner, `Command` to both `image` and `supervisor`
  - `Plan(Box<PlanError>)` -> deleted, each crate's own variants in its place
- `drivers/src/docker.rs`:
  - `HOST_NAME`, `Reach`, `Docker`, `with_timeout`, `reached`, `dialed`, `local`, `opened`, `transported`, `daemon` -> `docker/endpoint.rs`
  - `gone`, `filters`, `hashed`, `identified`, `warned`, `listed_volumes`, `inspected`, `discarded`, `observed` -> `docker/convergence.rs`
  - `changed` without its `Change::Pull` arm -> `containers/docker/convergence.rs`
  - `archived`, `read`, `written` -> `containers/docker/file.rs`
  - `spelled`, `pulled`, the `Change::Pull` arm of `changed` -> `containers/image/pull.rs`
- `drivers/src/docker/sweep.rs`:
  - `held`, `renewed` -> `containers/docker/deadline.rs`
  - `observed`, `cleared`, `removed`, `emptied`, `each` -> `containers/docker/sweep.rs`
- `drivers/src/fetch.rs`:
  - `Packed`, `fetched`, `installed` -> `containers/docker/download.rs`, which `machine` calls for Docker's install script
  - `exchanged` -> `hosts/supervisor/probe.rs`, HTTP over an SSH channel
- `drivers/src/share.rs`:
  - `Procedure` with its `TryFrom<Member>`, `Steps`, `Instance`, `planned`, `carried`, `TIMEOUT` -> `shares/procedure.rs`
  - `Instance` takes the ports and secrets `deployment` maps from `state`'s record, so `shares` reads no `state`
  - `container` -> deleted, as `shares` names no container
- `drivers/src/share/postgres.rs`:
  - `SUPERUSER`, `Address`, `planned`, `carried`, `read`, `connected`, `administered`, `issued`, `refused` -> `shares/postgres/server.rs`
  - `Template`, `Fixture`, `templated`, `fixed`, `numbered` -> `reconciliation/shares/postgres/fixture.rs`
  - `Session::Limits` arm of `carried`, the `LIMITS` read of `planned` -> `containers/docker/file.rs`, bytes `deployment` hands it
- `drivers/src/share/traefik.rs`: `planned` and `carried` -> `docker/file.rs` `read` and `written`, composed with `shares`' routers in `deployment`
- `drivers/src/ssh.rs`:
  - `Machine` with its `Debug`, `Remote` with its `client::Handler`, `connected`, `again`, `connecting` -> `hosts/ssh/connection.rs`
  - `RAISED`, `STAGED`, `Ran`, `ran`, `succeeded`, `written`, `spoken`, `spelled` -> `hosts/ssh/exec.rs`
  - `forwarded`, `dial_stdio`, `direct` -> `hosts/ssh/forward.rs`
- `drivers/src/supervisor.rs`:
  - `On`, `observed`, `shown`, `timed`, `found`, `changed`, `placed`, `digested`, `contents`, `os`, `hashed` -> `supervisor/control.rs`
  - `named`, `entries`, `laid`, `wrote`, `removed`, `command`, `ran`, `succeeded`, `failed`, `at` -> `hosts/supervisor/control.rs`
  - `answered` -> `hosts/supervisor/probe.rs`
  - `held` and `tidied` of copies, jobs, and logs -> `hosts/supervisor/trim.rs`
  - `held` and `tidied` of snapshots and roots, `walked`, `rooted`, `staged`, `standing` -> `containers/image/snapshot.rs`

### [02.9]-[PLANNER]

| [INDEX] | [CURRENT]                           | [FATE]  | [DESTINATION]                        | [TESTS]                 |
| :-----: | :---------------------------------- | :------ | :----------------------------------- | :---------------------- |
|  [01]   | `planner/Cargo.toml`                | Deleted | Rows join each crate by reader       | -                       |
|  [02]   | `planner/src/lib.rs`                | Deleted | `mod` lines of each crate            | -                       |
|  [03]   | `planner/src/error.rs`              | Splits  | Parts below                          | -                       |
|  [04]   | `planner/src/docker.rs`             | Splits  | Parts below                          | `docker: body`, `parts` |
|  [05]   | `planner/src/docker/access.rs`      | Moves   | `containers/docker/access.rs`        | `docker: access`        |
|  [06]   | `planner/src/docker/deadline.rs`    | Moves   | `containers/docker/deadline.rs`      | `docker: deadline`      |
|  [07]   | `planner/src/docker/guest.rs`       | Moves   | `containers/docker/guest.rs`         | `docker: guest`         |
|  [08]   | `planner/src/docker/probe.rs`       | Moves   | `containers/docker/probe.rs`         | `docker: probe`         |
|  [09]   | `planner/src/docker/registry.rs`    | Moves   | `containers/image/registry/token.rs` | `image: registry`       |
|  [10]   | `planner/src/folder.rs`             | Moves   | `reconciliation/plan/folder.rs`      | `plan: homes`           |
|  [11]   | `planner/src/machine.rs`            | Moves   | `hosts/machine/baseline.rs`          | `machine: baseline`     |
|  [12]   | `planner/src/plan.rs`               | Splits  | Parts below                          | `deployment: text`      |
|  [13]   | `planner/src/proxy.rs`              | Moves   | `reconciliation/shares/traefik.rs`   | `shares: traefik`       |
|  [14]   | `planner/src/session.rs`            | Splits  | Parts below                          | `session: labels`       |
|  [15]   | `planner/src/share.rs`              | Splits  | Parts below                          | `shares: postgres`      |
|  [16]   | `planner/src/supervisor.rs`         | Splits  | Parts below                          | `supervisor: daemon`    |
|  [17]   | `planner/src/supervisor/launchd.rs` | Moves   | `hosts/supervisor/launchd.rs`        | `supervisor: launchd`   |
|  [18]   | `planner/src/supervisor/systemd.rs` | Moves   | `hosts/supervisor/systemd.rs`        | `supervisor: systemd`   |
|  [19]   | `planner/src/tend.rs`               | Splits  | Parts below                          | `docker: sweep`         |
|  [20]   | `planner/src/variables.rs`          | Moves   | `reconciliation/plan/connection.rs`  | `plan: connection`      |

Parts:
- `planner/src/error.rs`:
  - `PlanError` with `Refused`, `Unported`, `Unrecorded`, `Unlogged`, `Unvalued`, `Unhomed` -> `reconciliation/plan/lib.rs`
  - `Held`, `Holder`, `held`, `Home`, `Listed`, `Unlisted`, `Grouped`, `Group`, `Nul`, `Platformless`, `Gateway` -> `DockerError`
  - `Bridgeless`, `Hash`, `Time`, `Instant`, `Path`, `Unported` -> `DockerError` in `containers/docker/lib.rs`
  - `Unbuilt`, `Undigested`, `Unsigned`, `Untunnelled` -> `ImageError`
  - `Status`, `Path`, `Broken` -> `SupervisorError`, and `Toml` -> `SharesError`
- `planner/src/docker.rs`:
  - `Store`, `SOCKET`, `FORWARDED`, `Gateway`, `Daemon`, `endpoint`, `gateway`, `daemon`, `allocated`, `outdated` -> `docker/endpoint.rs`
  - `Label`, `HELPER`, `HELPER_WITHIN`, `Project`, `project`, `name`, `network`, `helper_labels`, `unit` -> `docker/project.rs`
  - `containers`, `config_hash`, `labelled` -> `containers/docker/project.rs`
  - `Gate`, `Wanted`, `Formed`, `helper`, `log_config`, `wanted`, `parts`, `published`, `created` -> `containers/docker/container.rs`
  - `suffixed`, `resources!`, `cleared`, `updated` -> `containers/docker/container.rs`
  - `Observed`, `Change` without `Pull`, `Steps`, `planned` without its pulls, `named`, `inspected` -> `docker/convergence.rs`
  - `Image`, `Route`, `Signer`, `Pull`, `Undigest`, `image`, `images`, `carries`, `referenced`, `digested`, `stored` -> `image/pull.rs`
  - `tunnelled`, `registry` -> `containers/image/registry.rs`
  - `parts` takes each member's image digest and the proxy's flags and routers file as values `deployment` hands it
- `planner/src/plan.rs`:
  - `Thing`, `Act`, `Runs`, `Plan`, `Local`, `Row`, `Said`, `Copies`, `Rows`, their impls, `rows`, `placed` -> `deployment/text.rs`
  - `Install`, `installed` -> `hosts/supervisor/timer.rs`
  - `unheld` -> `reconciliation/plan/secrets.rs`
- `planner/src/session.rs`:
  - `Label`, `FIXTURE` -> `interface/document/session.rs`, as `docker`'s `Project::Fixture` and the hold message hold `Label`
  - `Hold`, `Counts`, `label`, `waits` -> `interface/session/labels.rs`
  - `fixture_owner` -> `reconciliation/deployment/fixture.rs`, its one reader
- `planner/src/share.rs`:
  - `Login`, `IDLE`, `Row`, `Home`, `Capacity`, `Server`, `Observed`, `Database`, `Work`, `Bound`, `Step` -> `shares/postgres.rs`
  - `migrator`, `mover`, `worked`, `senders`, `roles`, `sql`, `structure_hash`, `planned` -> `reconciliation/shares/postgres.rs`
  - `FIXTURE_REPLICAS`, `template` -> `reconciliation/shares/postgres/fixture.rs`
  - `Access`, `Rule`, `Held`, `Acl`, `rules`, `users` -> `reconciliation/shares/valkey.rs`
  - `Status`, `Kept`, `Objects`, `Identity`, `Action`, `policy`, `actions` -> `reconciliation/shares/seaweedfs.rs`
  - `Wanted` -> `reconciliation/shares/procedure.rs`
- `planner/src/supervisor.rs`:
  - `Kind`, `State`, `Change`, `File`, `Act`, `Status`, `Shown`, `Observed`, `Filed`, `own`, `prefixed`, `folder` -> `supervisor/daemon.rs`
  - `filed`, `uploaded`, `files`, `located`, `shown`, `disabled`, `labels`, `planned`, `decided`, `parsed`, `bounded`, `text` -> `daemon.rs`
  - `tend` as `housekeeping`, `timer` -> `hosts/supervisor/timer.rs`
  - `OWN` -> `reconciliation/plan/folder.rs`, and `path` -> `interface/document/host.rs`
- `planner/src/tend.rs`:
  - `Observed`, `Sweep`, `filters`, `renewing`, `swept`, `ending` -> `containers/docker/sweep.rs`
  - `Held` and `Trim` of copies, jobs, and logs, their part of `trimmed`, `daemon` -> `hosts/supervisor/trim.rs`
  - `Entry`, `Held` and `Trim` of snapshots and roots, `trimmed`'s `ended` -> `containers/image/snapshot.rs`
  - `MINUTES` -> `reconciliation/plan/folder.rs`, the period the timer, sweep, and trims read

### [02.10]-[CLI]

| [INDEX] | [CURRENT]                             | [FATE]  | [DESTINATION]                                  | [TESTS]                           |
| :-----: | :------------------------------------ | :------ | :--------------------------------------------- | :-------------------------------- |
|  [01]   | `cli/Cargo.toml`                      | Splits  | Parts below                                    | -                                 |
|  [02]   | `cli/src/main.rs`                     | Moves   | `interface/cli/main.rs`                        | `cli: plan`, `unlock`             |
|  [03]   | `cli/src/commands.rs`                 | Deleted | `mod` lines of `deployment` and `session`      | -                                 |
|  [04]   | `cli/src/error.rs`                    | Splits  | Parts below                                    | `cli: plan`, `unlock`             |
|  [05]   | `cli/src/host.rs`                     | Splits  | Parts below                                    | `cli: plan`                       |
|  [06]   | `cli/src/local.rs`                    | Splits  | Parts below                                    | `deployment: apply::docker`       |
|  [07]   | `cli/src/resources.rs`                | Moves   | `reconciliation/deployment/app_files.rs`       | `deployment: app_files`           |
|  [08]   | `cli/src/resources/cargo.rs`          | Moves   | `reconciliation/deployment/app_files/cargo.rs` | `codegen: app_files`              |
|  [09]   | `cli/src/commands/apply.rs`           | Moves   | `reconciliation/deployment/apply.rs`           | `deployment: apply::docker`       |
|  [10]   | `cli/src/commands/emit.rs`            | Moves   | `interface/cli/emit.rs`                        | `cli: emit`                       |
|  [11]   | `cli/src/commands/exec.rs`            | Moves   | `reconciliation/deployment/exec.rs`            | `deployment: exec`                |
|  [12]   | `cli/src/commands/plan.rs`            | Splits  | Parts below                                    | `cli: plan`                       |
|  [13]   | `cli/src/commands/probe.rs`           | Moves   | `probe` in `reconciliation/deployment/lib.rs`  | `supervisor: probe`               |
|  [14]   | `cli/src/commands/session.rs`         | Splits  | Parts below                                    | `session: serve`                  |
|  [15]   | `cli/src/commands/session/fixture.rs` | Splits  | Parts below                                    | `session: fixtures::docker`       |
|  [16]   | `cli/src/commands/tend.rs`            | Moves   | `reconciliation/deployment/housekeeping.rs`    | `deployment: housekeeping::macos` |
|  [17]   | `cli/src/commands/unlock.rs`          | Moves   | `reconciliation/deployment/bootstrap.rs`       | `cli: unlock`                     |
|  [18]   | `cli/src/commands/up.rs`              | Moves   | `reconciliation/deployment/up.rs`              | `deployment: up::docker`          |

Parts:
- `cli/Cargo.toml`:
  - `[[bin]] name = "zirbana" path = "main.rs"`, `clap`, `clap-verbosity-flag`, `sysexits`, `tracing-subscriber` -> `interface/cli/Cargo.toml`
  - `tempfile`, `rustix`, `serde`, `serde_path_to_error`, `nonempty-collections`, `itertools`, `thiserror`, `tokio` -> `cli`
  - `cargo_metadata`, `sysinfo`, `oci-spec`, `secrecy`, `futures`, `fs-err`, `http`, `jiff`, `rand` -> `deployment`
  - `serde_jcs`, `serde_json`, `serde_with`, `tokio-util`, `tracing`, `rustix` with `pty` and `termios` -> `deployment`
  - `jsonrpsee-types`, `rustix` with `process`, `sysinfo`, `tokio-util`, `serde_with`, `derive_more` -> `interface/session/Cargo.toml`
- `cli/src/error.rs`:
  - `Found`, `definitions`, `site`, cli's `Program` and `Operation` arms, cli's `EngineError` arms -> `CliError` in `cli/main.rs`
  - `CliError` wraps `DeploymentError` and `SessionError` by `#[from]`, each crate mapping its own exit codes
  - `Unbucketed`, `Printed`, `Exchange`, `bucket`, `stored`, `stranger`, the system crates' arms and exit mappings -> `DeploymentError`
  - `Fact::Process`, `Operation`'s `Detach`, `Files`, `Listen`, `Accept`, `Relay`, the session arms -> `SessionError`
- `cli/src/host.rs`:
  - `Home`, `Host` as clap arguments, `Scoped`, `Swept`, `normal`, `runtime` -> `interface/cli/main.rs`
  - Plain `Host` record `cli` builds from its arguments, `processors`, `unread`, `printed` -> `reconciliation/deployment/lib.rs`
  - `SYSTEM` -> `interface/document/host.rs`, beside `Os`
- `cli/src/local.rs`:
  - `needed` -> `containers/docker/guest.rs`, and `docker` -> `containers/docker/endpoint.rs`
  - `pulls` -> `containers/image/pull.rs`
  - `install` -> `hosts/supervisor/timer.rs`, and `changes` -> `hosts/supervisor/lib.rs`
  - `steps`, `agent` -> `reconciliation/deployment/plan.rs`, each composing `docker` with `image` or `supervisor`
- `cli/src/commands/plan.rs`:
  - `Target`, `targeted` -> `interface/cli/main.rs`
  - `Mode`, `local`, `run` with `placed` -> `reconciliation/deployment/plan.rs`
  - `placed`'s store check (`r2`, `checked`) -> `reconciliation/deployment/bootstrap.rs`
- `cli/src/commands/session.rs`:
  - `ServeMethod`, `AttachMethod`, `Hold`, `Release`, `Fixed` -> `interface/document/session.rs`
  - `Session`, `Served`, `waited` -> `interface/cli/main.rs`
  - `codec`, `held` with `parsed`, `connected`, `started` -> `reconciliation/deployment/session.rs`, the client `up` holds a label by
  - `VERSION`, `refusal`, `requested`, `decoded`, `response`, `internal`, `serve`, `served` -> `interface/session/serve.rs`
  - `attach` -> `interface/session/attach.rs`
- `cli/src/commands/session/fixture.rs`:
  - `Instance`, `Asked` -> `interface/document/session.rs`
  - `Held`, `cleared`, `started`, `released` -> `reconciliation/deployment/fixture.rs`, one orchestration with `up`

### [02.11]-[CODEGEN]

| [INDEX] | [CURRENT]                             | [FATE] | [DESTINATION]                              | [TESTS]              |
| :-----: | :------------------------------------ | :----- | :----------------------------------------- | :------------------- |
|  [01]   | `codegen/Cargo.toml`                  | Moves  | `interface/codegen/Cargo.toml`             | -                    |
|  [02]   | `codegen/src/lib.rs`                  | Moves  | `interface/codegen/lib.rs`                 | `codegen: app_files` |
|  [03]   | `codegen/src/error.rs`                | Moves  | `interface/codegen/lib.rs`                 | `codegen: builders`  |
|  [04]   | `codegen/src/description.rs`          | Moves  | `interface/codegen/description.rs`         | `codegen: builders`  |
|  [05]   | `codegen/src/description/read.rs`     | Moves  | `interface/codegen/description/read.rs`    | `codegen: builders`  |
|  [06]   | `codegen/src/schema.rs`               | Moves  | `interface/codegen/schema.rs`              | `codegen: builders`  |
|  [07]   | `codegen/src/csharp.rs`               | Moves  | `interface/codegen/csharp.rs`              | `codegen: app_files` |
|  [08]   | `codegen/src/rust.rs`                 | Moves  | `interface/codegen/rust.rs`                | `codegen: app_files` |
|  [09]   | `codegen/src/python.rs`               | Moves  | `interface/codegen/python.rs`              | -                    |
|  [10]   | `codegen/src/python/builders.rs`      | Moves  | `interface/codegen/python/builders.rs`     | `codegen: builders`  |
|  [11]   | `codegen/src/python/resources.rs`     | Moves  | `interface/codegen/python/app_file.rs`     | `codegen: app_files` |
|  [12]   | `codegen/src/python/types.rs`         | Moves  | `interface/codegen/python/types.rs`        | `codegen: builders`  |
|  [13]   | `codegen/src/typescript.rs`           | Moves  | `interface/codegen/typescript.rs`          | -                    |
|  [14]   | `codegen/src/typescript/builders.rs`  | Moves  | `interface/codegen/typescript/builders.rs` | `codegen: builders`  |
|  [15]   | `codegen/src/typescript/resources.rs` | Moves  | `interface/codegen/typescript/app_file.rs` | `codegen: app_files` |
|  [16]   | `codegen/src/typescript/tsconfig.rs`  | Moves  | `interface/codegen/typescript/tsconfig.rs` | `codegen: app_files` |

- `codegen/src/error.rs`: `Fault`, `Unbuilt`, `Unmade`, `Named` and `CodegenError` join `lib.rs`, `ConfigError`'s variants joining `CodegenError`
- `codegen/Cargo.toml`: rows `zirbana-catalog` and `zirbana-types` leave for `zirbana-document`

### [02.12]-[WORKER]

| [INDEX] | [CURRENT]                                | [FATE]  | [DESTINATION]                                  | [TESTS]                    |
| :-----: | :--------------------------------------- | :------ | :--------------------------------------------- | :------------------------- |
|  [01]   | `worker/Cargo.toml`                      | Splits  | Parts below                                    | -                          |
|  [02]   | `worker/src/lib.rs`                      | Moves   | `background-work/worker/lib.rs`                | `worker: memory`           |
|  [03]   | `worker/src/error.rs`                    | Moves   | `background-work/worker/lib.rs`                | `worker: postgres::docker` |
|  [04]   | `worker/src/decisions.rs`                | Moves   | `background-work/worker/decisions.rs`          | `worker: schedule`         |
|  [05]   | `worker/src/memory.rs`                   | Moves   | `background-work/worker/memory.rs`             | `worker: memory`           |
|  [06]   | `worker/src/messages.rs`                 | Moves   | `background-work/worker/messages.rs`           | `worker: messages`         |
|  [07]   | `worker/src/postgres.rs`                 | Moves   | `background-work/worker/postgres.rs`           | `worker: postgres::docker` |
|  [08]   | `worker/src/task.rs`                     | Moves   | `background-work/worker/task.rs`               | `worker: memory`           |
|  [09]   | `worker/migrations/5_work.sql`           | Moves   | `background-work/worker/migrations/5_work.sql` | `worker: postgres::docker` |
|  [10]   | `worker/tests/main.rs`                   | Moves   | `tests/background-work/worker/main.rs`         | Suite root                 |
|  [11]   | `worker/tests/cases.rs`                  | Moves   | `tests/background-work/worker/cases.rs`        | `worker: cases`            |
|  [12]   | `worker/tests/memory.rs`                 | Moves   | `tests/background-work/worker/memory.rs`       | `worker: memory`           |
|  [13]   | `worker/tests/messages.rs`               | Moves   | `tests/background-work/worker/messages.rs`     | `worker: messages`         |
|  [14]   | `worker/tests/schedule.rs`               | Moves   | `tests/background-work/worker/schedule.rs`     | `worker: schedule`         |
|  [15]   | `worker/tests/.messages.rs.pending-snap` | Deleted | Untracked `insta` output of a concurrent run   | -                          |

- `worker/Cargo.toml`: `[package]`, `[features]`, `[dependencies]`, `[lints]` stay with the crate, its `[[test]]` and `[dev-dependencies]` going to `zirbana-worker-tests`
- `worker/tests/*`: C2 moves them inside `crates/background-work/worker/tests` with the crate, and W1 moves them to the suite
- `sqlx::migrate!("./migrations")` reads beside the crate's manifest, so the folder moves with `Cargo.toml` and the macro stays

### [02.13]-[XTASK_AND_PACKAGES]

| [INDEX] | [CURRENT]                                | [FATE] | [DESTINATION]                                 | [TESTS]       |
| :-----: | :--------------------------------------- | :----- | :-------------------------------------------- | :------------ |
|  [01]   | `xtask/Cargo.toml`                       | Moves  | `xtask/Cargo.toml`                            | -             |
|  [02]   | `xtask/src/main.rs`                      | Moves  | `xtask/main.rs`                               | `xtask/tests` |
|  [03]   | `xtask/src/lib.rs`                       | Moves  | `xtask/lib.rs`                                | `xtask/tests` |
|  [04]   | `xtask/src/bump.rs`                      | Moves  | `xtask/bump.rs`                               | -             |
|  [05]   | `xtask/tests/generated.rs`               | Moves  | `xtask/tests/generated.rs`, in place          | -             |
|  [06]   | `packages/python/zirbana/pyproject.toml` | Moves  | `manifest-path` row on `crates/interface/cli` | `pytest`      |

- `xtask/src/bump.rs` keeps a `.rs` file only under a `src` component, so C2 walks every `.rs` under `crates`
- No `package.json`, `.csproj`, or `Directory.Build.props` names a crate path or a Cargo call

## [03]-[TESTS]

Suites sit at `tests/<category>/<crate>`, package `zirbana-<crate>-tests`. Crate tasks move kept cases there by R12, and C2 keeps the `tests` package with its imports rewritten and `tests/src/docker.rs` renamed `body.rs`.

### [03.1]-[FILES]

| [INDEX] | [CURRENT]                       | [FATE]  | [SUITE]      | [MODULE]                 |
| :-----: | :------------------------------ | :------ | :----------- | :----------------------- |
|  [01]   | `tests/Cargo.toml`              | Deleted | Each suite   | Its `Cargo.toml`         |
|  [02]   | `tests/src/lib.rs`              | Deleted | Each suite   | Its `main.rs`            |
|  [03]   | `tests/src/commands.rs`         | Deleted | Each suite   | `mod` lines of `main.rs` |
|  [04]   | `tests/src/access.rs`           | Moves   | `docker`     | `access`                 |
|  [05]   | `tests/src/apps.rs`             | Moves   | `document`   | `apps`                   |
|  [06]   | `tests/src/bases.rs`            | Moves   | `image`      | `bases`                  |
|  [07]   | `tests/src/bucket.rs`           | Moves   | `state`      | `bucket`                 |
|  [08]   | `tests/src/builders.rs`         | Moves   | `codegen`    | `builders`               |
|  [09]   | `tests/src/catalog.rs`          | Splits  | Parts below  | Parts below              |
|  [10]   | `tests/src/commands/emit.rs`    | Splits  | Parts below  | Parts below              |
|  [11]   | `tests/src/commands/exec.rs`    | Moves   | `deployment` | `exec`                   |
|  [12]   | `tests/src/commands/plan.rs`    | Moves   | `cli`        | `plan`                   |
|  [13]   | `tests/src/commands/session.rs` | Moves   | `session`    | `serve`, `serve::macos`  |
|  [14]   | `tests/src/commands/tend.rs`    | Moves   | `deployment` | `housekeeping::macos`    |
|  [15]   | `tests/src/commands/unlock.rs`  | Moves   | `cli`        | `unlock`                 |
|  [16]   | `tests/src/deadline.rs`         | Moves   | `docker`     | `deadline`               |
|  [17]   | `tests/src/docker.rs`           | Splits  | Parts below  | Parts below              |
|  [18]   | `tests/src/document.rs`         | Splits  | Parts below  | Parts below              |
|  [19]   | `tests/src/environments.rs`     | Moves   | `document`   | `environments`           |
|  [20]   | `tests/src/executor.rs`         | Moves   | `deployment` | `walk`                   |
|  [21]   | `tests/src/files.rs`            | Moves   | `state`      | `file`                   |
|  [22]   | `tests/src/guest.rs`            | Moves   | `docker`     | `guest`                  |
|  [23]   | `tests/src/homes.rs`            | Moves   | `plan`       | `homes`                  |
|  [24]   | `tests/src/identity.rs`         | Moves   | `document`   | `identity`               |
|  [25]   | `tests/src/instances.rs`        | Moves   | `plan`       | `instances`              |
|  [26]   | `tests/src/keep.rs`             | Splits  | Parts below  | Parts below              |
|  [27]   | `tests/src/launchd.rs`          | Moves   | `supervisor` | `launchd`                |
|  [28]   | `tests/src/local.rs`            | Moves   | `document`   | `local`                  |
|  [29]   | `tests/src/machine.rs`          | Moves   | `machine`    | `baseline`               |
|  [30]   | `tests/src/members.rs`          | Moves   | `document`   | `members`                |
|  [31]   | `tests/src/parts.rs`            | Moves   | `docker`     | `parts`                  |
|  [32]   | `tests/src/placement.rs`        | Moves   | `plan`       | `placement`              |
|  [33]   | `tests/src/plan.rs`             | Splits  | Parts below  | Parts below              |
|  [34]   | `tests/src/probe.rs`            | Moves   | `docker`     | `probe`                  |
|  [35]   | `tests/src/proxy.rs`            | Moves   | `shares`     | `traefik`                |
|  [36]   | `tests/src/registry.rs`         | Moves   | `image`      | `registry`               |
|  [37]   | `tests/src/resolver.rs`         | Moves   | `plan`       | `resolution`             |
|  [38]   | `tests/src/resources.rs`        | Moves   | `codegen`    | `app_files`              |
|  [39]   | `tests/src/routes.rs`           | Moves   | `plan`       | `routes`                 |
|  [40]   | `tests/src/secrets.rs`          | Moves   | `plan`       | `secrets`                |
|  [41]   | `tests/src/session.rs`          | Moves   | `session`    | `labels`                 |
|  [42]   | `tests/src/shares.rs`           | Moves   | `shares`     | `postgres`               |
|  [43]   | `tests/src/spellings.rs`        | Moves   | `plan`       | `spellings`              |
|  [44]   | `tests/src/store.rs`            | Splits  | Parts below  | Parts below              |
|  [45]   | `tests/src/supervisor.rs`       | Moves   | `supervisor` | `daemon`                 |
|  [46]   | `tests/src/systemd.rs`          | Moves   | `supervisor` | `systemd`                |
|  [47]   | `tests/src/tend.rs`             | Splits  | Parts below  | Parts below              |
|  [48]   | `tests/src/users.rs`            | Splits  | Parts below  | Parts below              |
|  [49]   | `tests/src/variables.rs`        | Moves   | `plan`       | `connection`             |
|  [50]   | `tests/src/vendors.rs`          | Moves   | `document`   | `vendors`                |
|  [51]   | `tests/src/work.rs`             | Moves   | `shares`     | `postgres`               |

Parts:
- `tests/src/catalog.rs`:
  - `extension_the_members_image_does_not_hold_is_refused_at_its_path` -> `document`, `members`
  - Every other case and helper -> `plan`, `instances`
- `tests/src/commands/emit.rs`:
  - `each_fixture_definition_prints_the_document_beside_it` -> `codegen`, `conformance`
  - `app_file_sits_where_its_project_reads_it_in_a_folder_ignoring_itself` -> `deployment`, `app_files`
  - `app_file_takes_a_new_files_mode_and_is_written_again_only_when_its_bytes_differ` -> `deployment`, `app_files`
  - `run_writing_app_files_records_its_root_and_gives_each_fixture_its_structure_from_it` -> `deployment`, `app_files`
  - `app_file_refused_or_left_out_writes_nothing`, `python_app_imports_its_resources_and_fixtures_from_inside_its_package` -> same
  - Every other case and helper -> `cli`, `emit`
- `tests/src/docker.rs`:
  - `docker_of_this_computer_answers_at_the_socket_its_system_holds` -> `docker`, `endpoint`
  - `docker_older_than_the_api_the_engine_names_is_known_by_its_refusal` -> `docker`, `endpoint`
  - `engines_registry_is_pulled_at_its_pin_and_publishes_on_loopback_alone_over_its_own_volume_with_bounded_logs` -> `image`, `registry`
  - `app_image_is_pulled_through_the_tunnel_at_its_manifest_and_held_under_its_stores_digest` -> `image`, `pull`
  - `member_built_here_is_pulled_from_each_registry_at_its_manifest_then_built_and_held_under_its_stores_digest` -> `image`, `pull`
  - `a_pull_a_registry_signs_with_no_credential_held_is_refused_naming_each_image_and_its_registry` -> `image`, `pull`
  - `a_pull_a_registry_signs_beside_a_held_value_that_does_not_decode_is_refused_naming_each_image_and_the_decode` -> same
  - `a_held_value_that_does_not_decode_leaves_a_plan_that_signs_nothing_to_run` -> `image`, `pull`
  - `a_signed_pull_carries_its_signer_into_the_pull_and_prints_only_its_host`, `pulled_at_three_registries` -> `image`, `pull`
  - `Failure` -> the one error type of `zirbana-testing`
  - Every other case, constant, and fixture helper -> `docker`, `body`
- `tests/src/document.rs`:
  - Its five cases -> `document`, `decode`
  - `decode`, `checked`, `assert_refusals`, `assert_refused_at`, `directory`, `thing` -> `zirbana-testing-engine`, read by five suites
- `tests/src/keep.rs`:
  - `probe_written_for_its_unit_reads_back_as_the_probe_stated` -> `document`, `keep`
  - Every other case and helper -> `plan`, `keep`, as they call the resolver's refusals
- `tests/src/plan.rs`:
  - `credential_is_held_where_every_variable_of_one_of_its_sets_is` -> `plan`, `secrets`
  - `timer_is_loaded_where_unloaded_and_rewritten_where_a_file_differs` -> `supervisor`, `timer`
  - Every other case and helper -> `deployment`, `text`
- `tests/src/store.rs`:
  - `every_wanted_port_takes_one_loopback_port_of_its_own`, `unheld` -> `docker`, `ports`
  - `a_kept_port_another_process_holds_is_replaced_where_its_instance_is_wanted` -> `docker`, `ports`
  - `a_kept_port_docker_refused_is_replaced_though_its_bind_would_pass` -> `docker`, `ports`
  - Every other case and helper -> `state`, `record`
- `tests/src/tend.rs`:
  - `expiring_container_past_the_deadline_in_force_goes_with_every_file_no_staying_one_holds` -> `docker`, `sweep`
  - `helper_goes_once_the_end_its_time_states_falls_before_the_previous_sweep` -> `docker`, `sweep`
  - `renewal_reads_the_traffic_of_each_expiring_container_renewed_by_activity_with_a_time` -> `docker`, `sweep`
  - `session_object_goes_once_the_socket_of_its_engine_does_not_answer` -> `session`, `reaping`
  - `snapshot_repository_whose_walked_folder_is_gone_is_removed_and_a_staging_one_goes_once_older_than_the_previous_sweep` -> `image`
  - Log, copy, and timer log cases with `rotated`, `sized`, `plist`, `unit` -> `supervisor`, `trim`
  - `labels`, `container`, `set` follow their readers, and the snapshot case's module is `snapshot`
- `tests/src/users.rs`:
  - `a_users_rules_grant_its_prefix_over_the_sha_256_of_its_password` -> `shares`, `valkey`
  - `each_user_not_current_is_set_and_each_unasked_user_is_set_off` -> `shares`, `valkey`
  - Bucket share cases and `listing` -> `shares`, `seaweedfs`
- Error enums of 25 files join the one error type of `zirbana-testing`, and each binary run reads the path `zirbana-testing-engine` states

### [03.2]-[SNAPSHOTS_AND_FIXTURES]

| [INDEX] | [FAMILY]                            | [COUNT] | [DESTINATION]                               |
| :-----: | :---------------------------------- | ------: | :------------------------------------------ |
|  [01]   | `<case>-<app>-<language>` app files |     100 | `tests/interface/codegen/snapshots`         |
|  [02]   | `bases-*`                           |      12 | `tests/containers/image/snapshots`          |
|  [03]   | `guest-file`, `proxy-fronts`        |       2 | `tests/containers/docker/snapshots`         |
|  [04]   | `launchd-*`, `systemd-*`            |      10 | `tests/hosts/supervisor/snapshots`          |
|  [05]   | `plan-*`                            |       6 | `tests/reconciliation/deployment/snapshots` |
|  [06]   | `proxy-buckets`                     |       1 | `tests/reconciliation/shares/snapshots`     |

Fixtures:
- `tests/fixtures/definitions/<case>/` (69 files) and `tests/fixtures/tsconfig.json` stay in place
- `tests/fixtures/bases/` (3 files) -> `tests/containers/image/fixtures/bases`
- `tests/fixtures/store/` (2 files) -> `tests/reconciliation/state/fixtures/store`

## [04]-[LIVE_TESTS]

### [04.1]-[FILES]

| [INDEX] | [CURRENT]                                      | [FATE]  | [SUITE]      | [MODULE]                      |
| :-----: | :--------------------------------------------- | :------ | :----------- | :---------------------------- |
|  [01]   | `Cargo.toml`                                   | Deleted | Each suite   | Rows by reading suite         |
|  [02]   | `tests/live.rs`                                | Deleted | Each suite   | `main.rs` and `mod` lines     |
|  [03]   | `tests/support.rs`                             | Splits  | Parts below  | Parts below                   |
|  [04]   | `tests/here.rs`                                | Splits  | Parts below  | Parts below                   |
|  [05]   | `tests/here/answered.rs`                       | Moves   | `supervisor` | `probe`                       |
|  [06]   | `tests/here/unmanaged.rs`                      | Moves   | `supervisor` | `unmanaged::macos`            |
|  [07]   | `tests/snapshot_equals_git.rs`                 | Moves   | `image`      | `snapshot`                    |
|  [08]   | `tests/engine_binary_arrives.rs`               | Splits  | Parts below  | Parts below                   |
|  [09]   | `tests/registry_read_answers_a_pull.rs`        | Splits  | Parts below  | Parts below                   |
|  [10]   | `tests/apply_brings_docker_to_local.rs`        | Splits  | Parts below  | Parts below                   |
|  [11]   | `tests/bases_build_an_app.rs`                  | Splits  | Parts below  | Parts below                   |
|  [12]   | `tests/database_share_holds_its_grants.rs`     | Moves   | `shares`     | `postgres::docker`            |
|  [13]   | `tests/docker_answers_at_the_named_version.rs` | Moves   | `docker`     | `endpoint::docker`            |
|  [14]   | `tests/docker_installs_on_linux.rs`            | Splits  | Parts below  | Parts below                   |
|  [15]   | `tests/fixture_gives_each_test_a_database.rs`  | Moves   | `session`    | `fixtures::docker`            |
|  [16]   | `tests/guest_starts_under_its_home.rs`         | Splits  | Parts below  | Parts below                   |
|  [17]   | `tests/image_builds_over_grpc.rs`              | Splits  | Parts below  | Parts below                   |
|  [18]   | `tests/launchd_keeps_a_job.rs`                 | Moves   | `supervisor` | `launchd::macos`              |
|  [19]   | `tests/lima_alone_runs_docker.rs`              | Splits  | Parts below  | Parts below                   |
|  [20]   | `tests/member_image_reaches_one_digest.rs`     | Moves   | `image`      | `member::docker`              |
|  [21]   | `tests/parts_start_under_up.rs`                | Moves   | `deployment` | `parts::docker`               |
|  [22]   | `tests/plan_reads_the_secret_store.rs`         | Moves   | `vendors`    | `secrets::account`            |
|  [23]   | `tests/plan_sees_a_hand_change.rs`             | Moves   | `docker`     | `observation::docker`         |
|  [24]   | `tests/postgres_image_holds_its_extensions.rs` | Moves   | `image`      | `member::docker`              |
|  [25]   | `tests/postgres_store_keeps_its_work.rs`       | Splits  | Parts below  | Parts below                   |
|  [26]   | `tests/queue_share_sends_once.rs`              | Moves   | `shares`     | `queue::docker`               |
|  [27]   | `tests/ready_holds_until_the_probe_passes.rs`  | Moves   | `docker`     | `probe::docker`               |
|  [28]   | `tests/registry_reaches_a_machine.rs`          | Moves   | `image`      | `registry::remote`            |
|  [29]   | `tests/session_outlives_its_caller.rs`         | Splits  | Parts below  | Parts below                   |
|  [30]   | `tests/shares_of_valkey_and_seaweedfs.rs`      | Splits  | Parts below  | Parts below                   |
|  [31]   | `tests/signed_pull_reaches_the_daemon.rs`      | Moves   | `image`      | `registry::account`           |
|  [32]   | `tests/ssh_holds_a_bare_machine.rs`            | Splits  | Parts below  | Parts below                   |
|  [33]   | `tests/ssh_reaches_docker_on_a_machine.rs`     | Splits  | Parts below  | Parts below                   |
|  [34]   | `tests/store_locks_a_unit.rs`                  | Splits  | Parts below  | Parts below                   |
|  [35]   | `tests/supervisor_carries_out_a_plan.rs`       | Moves   | `supervisor` | `launchd::macos`              |
|  [36]   | `tests/systemd_keeps_a_unit.rs`                | Splits  | Parts below  | Parts below                   |
|  [37]   | `tests/tend_sweeps_this_computer.rs`           | Moves   | `deployment` | `housekeeping::macos::docker` |
|  [38]   | `tests/traffic_renews_a_deadline.rs`           | Moves   | `docker`     | `deadline::docker`            |
|  [39]   | `tests/up_serves_an_app.rs`                    | Moves   | `deployment` | `up::docker`                  |
|  [40]   | `tests/baseline_converges.rs`                  | Splits  | Parts below  | Parts below                   |

Parts, paths under `live-tests/tests/`:
- `support.rs`:
  - `succeeded`, `awaited` -> `zirbana-testing`, one checked run and one bounded wait
  - `socket`, `built`, `musl`, `SYSTEM`, `home`, `daemons`, `daemon` -> `zirbana-testing-engine`
  - `local_docker` -> `image`, `inner` -> `docker`, `settled` -> `supervisor`, each its one reading suite
- `live.rs`: its `#![feature]` line joins each engine suite's `main.rs`, and its `#[cfg]` lines move to `mod lima` and `mod macos` lines
- `here.rs`:
  - `every_request_names_the_version_and_the_host_over_a_connection_of_its_own` -> `docker`, `endpoint`
  - `an_upgraded_call_carries_its_stream_through_the_transport`, `answered` -> `docker`, `endpoint`
  - `a_socket_with_no_daemon_names_the_command_that_starts_docker` -> `docker`, `access`
  - Guest cases, `stood_in`, `PATH` -> `docker`, `guest`
- `engine_binary_arrives.rs`:
  - `through_each_package_manager_with_no_install_script_under_each_registry_size_limit_on_this_mac` -> `cli`, `packages::macos`
  - `through_each_package_manager_with_no_install_script_under_each_registry_size_limit_on_linux`, `Made` -> `packages::macos::docker`
  - Its shared types and helpers -> `cli`, `packages`, its zig wrappers and `dist` build to `musl` of `zirbana-testing-engine`
- `registry_read_answers_a_pull.rs`:
  - Anonymous and refused read cases -> `image`, `registry`
  - `a_public_image_is_read_anonymously_at_the_digest_docker_reads` -> `image`, `registry::docker`
  - `a_private_repository_is_read_signed_by_its_host`, the held-credential case, `configured` -> `image`, `registry::account`
- `apply_brings_docker_to_local.rs`:
  - `pull_that_finds_another_digest_than_the_plans_fails_naming_its_image_and_that_digest` -> `docker`, `objects::docker`
  - Every other case and helper -> `deployment`, `apply::docker`
- `bases_build_an_app.rs`:
  - Its six cases -> `image`, `bases::docker`
  - Its constants and helpers -> `image`, `bases`, read by `solve` too
  - `ran` -> `zirbana-testing`, and `Trial` -> the image suite's error enum
- `docker_installs_on_linux.rs`:
  - `docker_installs_on_a_fresh_linux_guest`, `GUEST`, `escaped` -> `docker`, `access::lima`
  - `docker_answers_inside_a_guest` -> `docker`, `access::inside`, its `#[ignore]` gone
  - `Guest` -> the one Lima stand-in of `zirbana-testing-engine`
- `guest_starts_under_its_home.rs`:
  - `a_program_is_fetched_again_where_its_receipt_names_another_pin_or_it_is_gone` -> `docker`, `guest::macos`
  - `the_guest_is_made_restarted_and_started_under_its_home`, `PATH` -> `docker`, `guest::lima`
  - `Home` -> the one Lima stand-in
- `image_builds_over_grpc.rs`:
  - Local build cases, `committed`, `filed`, `removed`, `BUSYBOX` -> `image`, `solve::docker`
  - `an_app_builds_on_a_machine_s_docker_from_this_computer_s_snapshot_through_a_forward_of_its_port` -> `image`, `solve::remote`
- `lima_alone_runs_docker.rs`: its cases and helpers -> `docker`, `guest::lima`, `Home` -> the one Lima stand-in
- `postgres_store_keeps_its_work.rs`:
  - Its cases and helpers -> `worker`, `postgres::docker`, `mod postgres` under `#[cfg(feature = "postgres")]`
  - `#[path]` of `cases.rs` -> the worker suite's one case list module
  - `on`, `Served::removed`, `Served`'s `docker` and `name`, `PASSWORD` -> deleted for the nextest setup script's server
- `session_outlives_its_caller.rs`:
  - `session_removes_a_killed_callers_objects_and_then_exits` and its helpers -> `session`, `reaping::docker`
  - `tend_removes_what_a_killed_session_process_left` -> `deployment`, `housekeeping::docker`
- `shares_of_valkey_and_seaweedfs.rs`:
  - Cache and kept data cases, `login`, `code`, `logged`, `users` -> `shares`, `valkey::docker`
  - `bucket_shares_reach_their_own_bucket_alone_are_retired_and_enabled_again` -> `shares`, `seaweedfs::docker`
  - `Case`, `cleared`, `port_of`, `kept` -> `shares`, and `socket` -> the Docker reach of `zirbana-testing-engine`
- `ssh_holds_a_bare_machine.rs`: its case, `Base`, `GUEST` -> `ssh`, `connection::lima`, `Home` -> the one Lima stand-in
- `ssh_reaches_docker_on_a_machine.rs`:
  - Its cases, `written_out`, `drawn` -> `ssh`, `connection::remote`
  - `variable`, `ssh`, `host_key` -> `zirbana-testing`, the `remote` prerequisite
  - `machine` -> each `remote` module calling `ssh`'s `connected`
- `store_locks_a_unit.rs`:
  - `a_named_plan_checks_its_store_on_r2_and_refuses_one_the_token_does_not_reach` -> `deployment`, `bootstrap::account`
  - Its other cases and helpers -> `state`, `bucket::account`, and `variable` -> `zirbana-testing`
- `systemd_keeps_a_unit.rs`:
  - `the_driver_carries_out_each_change_of_a_user_and_a_system_unit` and its helpers -> `supervisor`, `systemd::docker`
  - `inside_*` cases and helpers -> `supervisor`, `systemd::inside`, the prefix dropped and `tend` read `housekeeping`
- `baseline_converges.rs`: its case and helpers -> `machine`, `baseline::lima`, `Stand` -> the one Lima stand-in
- Per-file error enums join their suite's one error enum, which holds its crate's error and that of `zirbana-testing`

### [04.2]-[MATERIAL]

| [INDEX] | [TREE]                   | [FILES] | [DESTINATION]                             |
| :-----: | :----------------------- | ------: | :---------------------------------------- |
|  [01]   | `bases_build_an_app/`    |      35 | `tests/containers/image/fixtures/bases`   |
|  [02]   | `engine_binary_arrives/` |       8 | `tests/interface/cli/fixtures/packages`   |
|  [03]   | `systemd_keeps_a_unit/`  |       2 | `tests/hosts/supervisor/fixtures/systemd` |

## [05]-[CHECKS]

Counts over the 498 files of `crates/`, `tests/`, `live-tests/`, and `xtask/`:

| [INDEX] | [AREA]        | [MOVES] | [STAYS] | [SPLITS] | [DELETED] |
| :-----: | :------------ | ------: | ------: | -------: | --------: |
|  [01]   | `crates/`     |     105 |       0 |       32 |        14 |
|  [02]   | `tests/`      |     175 |      70 |        9 |         3 |
|  [03]   | `live-tests/` |      65 |       0 |       18 |         2 |
|  [04]   | `xtask/`      |       5 |       0 |        0 |         0 |
|  [05]   | Total         |     350 |      70 |       59 |        19 |

Graph checks:
- Cycles: [01]'s rows run in topological order, each crate reading rows above it alone, so no cycle forms
- Purity: `document` takes `types`, `catalog` member and base code, and vendor options, whose rows name no I/O crate
- Purity: `plan` takes `resolver`, `folder.rs` (`hmac-sha256`, `hex`), `connection.rs` (`url`, `secrecy`), and `StateUnit`
- Purity: `codegen` reads `document` alone and holds no file, process, or clock call
- One concept: each Docker, supervisor, share, machine, and registry module of [02] sits in one crate
- Renames: `containers` category, `ResourceKind` and `StateUnit` in `plan`, `housekeeping` for `tend`, `clients/<vendor>`
- Renames: `zirbana-testing` and `zirbana-testing-engine`, and `tests/src/docker.rs` as `body`
- Names: `catalog`'s `Unit` becomes `Service`, `variables.rs` becomes `connection.rs`, and `resources` becomes `app_file`

## [06]-[DECISIONS]

Places the settled documents leave open or contradict, each with its evidence and answer:
- `types/src/host.rs`: path-dispositions C2 sends it to `supervisor`, foundations [09] review point [06] to `document`
  - Answer: `document`, as `ssh` reads `Scope` and `docker` reads `Os`
- `drivers/src/docker/context.rs`: path-dispositions C2 sends it to `docker`, and its one item `evaluated` reads `Evaluation` and `reading`
  - Answer: `image`, holder of closure readings by ARCHITECTURE [02.3]
- `planner/src/plan.rs`: foundations [04.5] sends it to `plan`, and `Local` names `docker::Steps`, `Guest`, `supervisor::Change`
  - Answer: `deployment/text.rs`, `unheld` alone to `plan`, until D05 prints the one operation graph
- `planner/src/proxy.rs`: `docker::parts` calls `fronted` (`docker.rs:349`), and `docker` reads no `shares`
  - Answer: `shares/traefik.rs`, `parts` taking its flags and routers file as values
- `store/src/exchange.rs` and `written`: path-dispositions C2 deletes them, and `docker`, `image`, `machine`, `vendors`, `state` read them
  - No crate all five may read holds HTTP, so C2 calls `reqwest` and `NamedTempFile::persist` at each site
  - `reqwest` joins `Cargo.toml` and `deny.toml` in C2, owner of ledger row [40], and `hyper-rustls` leaves by foundations [07.3]
- `fetch.rs` `exchanged`: foundations [09] point [09] keeps `hyper` at `image` for `registry.rs:77`, a loopback `TcpStream` `reqwest` reaches
  - Answer: `exchanged` at `supervisor/probe.rs` alone, an SSH channel stream
- `catalog`'s `Member` and `Machine` collide in `document` with `slots`' `Member` and `environment`'s `Machine`
  - Answer: one `Member`, its stated variant alone deserializing, which `schemars_derive` 1.2.3 drops from the schema
  - `Machine` goes for `NEVec<Service>`, its one field
- `catalog::folder` collides with `app.rs`'s `folder`: it becomes `Base::folder`
- `StateUnit`: ARCHITECTURE [02.2] puts it in `Address` of `plan`, so `store`'s `Unit` moves to `plan/address.rs`
- `Label`, `FIXTURE`, `OWN`, `MINUTES`, `path`, `SYSTEM`: read below `session` and `supervisor`
  - Answer: `Label` and `FIXTURE` to `document/session.rs`, `OWN` and `MINUTES` to `plan/folder.rs`, `path` and `SYSTEM` to `document/host.rs`
- `held` and `codec` of `session.rs`: `up` holds a label through them, so `deployment` owns them and `session` reads them
- ARCHITECTURE [07.3] draws no edge for reads the code holds: `cli` and `deployment` reading `document`, `cli` and `session` reading `plan`
  - Answer: each edge joins the graph, pure crates below, so no cycle forms
- `zirbana-testing-engine` reads `document` and `plan`: `support.rs`'s `home` and `daemons` and `document.rs`'s decode helpers read them
- Credential variable names (`DOCKER_AUTH_CONFIG`, `TOKEN` rows) are arguments of `cli`, so they sit in `document`
- `ported`: foundations [04.5] sends it to `docker`, PLAN's D07 line hands port draws to D09, so C2 keeps it in `state`
- `xtask/tests/generated.rs`: path-dispositions X2 names a `tests/fixtures/resources/portfolio` constant the file lacks
  - Answer: it stays in place, as ARCHITECTURE [07.4] states
- `tend` timer label `zirbana.tend.<digest>` names installed jobs, so its text changes with D14, whose housekeeping removes the old label
- `app_file`: ARCHITECTURE [05.1] names app file writers, so `resources` modules of `codegen`, `cli`, and `tests` take `app_file`
- Foundations [05.8] rows the code contradicts:
  - [13], [46], [83]: housekeeping cases go to `deployment` `housekeeping`, and `tests/src/tend.rs` splits by owner
  - [25], [42]: `keep.rs` and `spellings.rs` call the resolver, so `plan`
  - [32]: `tests/src/plan.rs` follows `text.rs` to `deployment`, and [43]'s port cases go to `docker` `ports`
  - [48]: `variables.rs` cases take `connection`, as `Value<T>` names a value of `plan`
  - [50]: `work.rs` calls `planner::share`, so `shares`
  - [57]: `here.rs`'s socket case calls `access::accessed`, so `access`
  - [58]: `here/answered.rs` calls `supervisor::answered`, so `supervisor` `probe`
  - [61]: `engine_binary_arrives` builds `aarch64-apple-darwin` in both cases, so `packages::macos`
  - [63]: Digest case calls `changed` alone, so `docker` `objects::docker`
  - [76]: Its `tend` case goes to `deployment` `housekeeping::docker`
  - [86]: Fetch case starts no guest, so `guest::macos`
  - [92]: Plan store check goes to `deployment` `bootstrap::account`, and [92] and [93] need no Docker
  - [21], [53], [73], [95] to [98]: counts and names the tree no longer holds

## [07]-[ORDER]

C2 moves crates in topological order, each step compiling the workspace: a step builds one crate from every part [02] sends it, rewrites the readers left in old crates, `tests`, and `live-tests`, and deletes each old crate it empties:
1. `worker` to `background-work/worker`, reading no crate
2. `document` from `types`, `document`, the member and base code of `catalog`, vendor options, and the items [06] sends it
3. `codegen`, reading `document` alone
4. `plan` from `resolver`, `folder.rs`, `variables.rs`, `unheld`, `OWN`, `MINUTES`, and `StateUnit`, deleting `resolver`
5. `ssh` from `drivers/src/ssh.rs` and the `SshError` variants
6. `state` from `store` but `r2` and `exchange.rs`, its bucket calls on `reqwest`
7. `docker` from both crates' `docker` code, `sweep`, `download`, and `file`, member images and the proxy file reaching `parts` as values
8. `image` from closures, recipes, `git.rs`, both registry modules, `solve.rs`, pulls, and snapshot trims, deleting `types` and `catalog`
9. `machine` from both `machine.rs` files
10. `supervisor` from both `supervisor` trees, trims, the timer, and `exchanged`
11. `shares` from `share.rs`, `share/*`, and `proxy.rs`, its `Instance` built from values
12. `vendors` from `secrets.rs` and Cloudflare's `API`, `REGION`, `endpoint`, deleting `providers` and `drivers`
13. `deployment` from `executor`, `text.rs`, `r2`, and each command's logic, deleting `executor`, `store`, and `exchange.rs`
14. `session` from `serve`, `attach`, and the labels, deleting `planner`
15. `cli` to `interface/cli`, then `xtask` without `src/`, `pyproject.toml`'s `manifest-path`, and each gate task and `deny.toml` row
