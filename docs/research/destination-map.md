# [DESTINATION_MAP]

Destination of every file under `crates/`, `tests/`, `live-tests/`, and `xtask/` for C2's move, each new crate's concern and edges, and the order C2 moves crates in. Each crate task reads it for its cases' destinations, and Z1 deletes it with the last case it moves.

## [01]-[CRATES]

Crates C2 builds, each at `crates/<category>/<crate>` with no `src/`, its error enum in `lib.rs` (`main.rs` for `cli`), in topological order:

| [INDEX] | [CRATE]                     | [HOLDS]                                    | [READS_IN_C2]                                          |
| :-----: | :-------------------------- | :----------------------------------------- | :----------------------------------------------------- |
|  [01]   | `background-work/worker`    | Core, stores, decisions, messages          | None                                                   |
|  [02]   | `interface/document`        | Shapes, members, bases, vendor options     | None                                                   |
|  [03]   | `interface/codegen`         | Description decode, writers                | `document`                                             |
|  [04]   | `reconciliation/plan`       | Resolution, placement, connection, folders | `document`                                             |
|  [05]   | `hosts/ssh`                 | Connection, exec, staged writes, forwards  | `document`                                             |
|  [06]   | `reconciliation/shares`     | Share procedures and renderers             | `document`, `plan`, `worker`                           |
|  [07]   | `integrations/vendors`      | Doppler and Cloudflare calls               | `document`                                             |
|  [08]   | `reconciliation/state`      | Records, file and bucket forms, locks      | `document`, `plan`                                     |
|  [09]   | `containers/docker`         | Endpoints, containers, files, guest, sweep | `document`, `plan`, `ssh`                              |
|  [10]   | `containers/image`          | Snapshot, closures, solve, acquisition     | `document`, `plan`, `ssh`, `docker`                    |
|  [11]   | `hosts/machine`             | Baseline                                   | `document`, `plan`, `ssh`, `docker`                    |
|  [12]   | `hosts/supervisor`          | Daemons, probes, trims, housekeeping timer | `document`, `plan`, `ssh`                              |
|  [13]   | `reconciliation/deployment` | Plan assembly, walk, bootstrap, commands   | `document`, `plan`, `state`, `codegen`, systems        |
|  [14]   | `interface/session`         | Serve, attach, run-label reaping           | `document`, `plan`, `docker`, `deployment`             |
|  [15]   | `interface/cli`             | Arguments, `emit`, `probe`, exit codes     | `session`, `deployment`, `supervisor`, `codegen`, pure |

- Pure crates `cli` reads are `document` and `plan`, and systems `deployment` reads in C2 are `docker`, `image`, `supervisor`, `shares`, and `vendors`; its `ssh` and `machine` edges enter with D13 and D19
- `xtask` reads `document` and `codegen`, and gains `worker` with its `schemars` feature in X2
- `vendors` gains `plan` and the `clients` packages in V1 and D16
- `zirbana-testing` reads no crate, and `zirbana-testing-engine` reads it, `document`, `plan`, `ssh`, `docker`, and the engine binary
- `kubernetes`, `relay`, `gateway`, `worker-c`, and `clients/<vendor>` hold no current code, so C2 makes no folder for them

## [02]-[SOURCE]

Each table lists one old crate by its path under `crates/`, destinations under `crates/`, and the suite holding its cases as `<suite>: <module>` under `tests/<category>/<suite>`. Fates are `Moves` (whole), `Splits` (parts below the table), and `Deleted` (replacement named). Parts name destinations as `<crate>/<module>`, the category given in [01], and error variants by the enum they join.

Old crate roots (`Cargo.toml`, `src/lib.rs`, `src/main.rs`) stay as residual roots until the step of [07] that moves their last item. Residuals read new crates and each other, and no new crate reads a residual.

### [02.1]-[TYPES]

| [INDEX] | [CURRENT]               | [FATE]  | [DESTINATION]                                     | [TESTS]              |
| :-----: | :---------------------- | :------ | :------------------------------------------------ | :------------------- |
|  [01]   | `types/Cargo.toml`      | Deleted | Rows join `document`, `base64` `image`, at step 9 | -                    |
|  [02]   | `types/src/lib.rs`      | Deleted | `pub use` rows of `document/lib.rs`, at step 9    | -                    |
|  [03]   | `types/src/category.rs` | Moves   | `interface/document/category.rs`                  | `document: vendors`  |
|  [04]   | `types/src/host.rs`     | Moves   | `interface/document/host.rs`                      | `document: local`    |
|  [05]   | `types/src/identity.rs` | Splits  | Parts below                                       | `document: identity` |
|  [06]   | `types/src/keep.rs`     | Moves   | `interface/document/keep.rs`                      | `document: keep`     |
|  [07]   | `types/src/measure.rs`  | Moves   | `interface/document/measure.rs`                   | `document: decode`   |
|  [08]   | `types/src/refusal.rs`  | Moves   | `interface/document/refusal.rs`                   | `document: decode`   |
|  [09]   | `types/src/registry.rs` | Splits  | Parts below                                       | `image: registry`    |
|  [10]   | `types/src/role.rs`     | Moves   | `interface/document/role.rs`                      | `codegen: builders`  |
|  [11]   | `types/src/secret.rs`   | Moves   | `interface/document/secret.rs`                    | `plan: secrets`      |
|  [12]   | `types/src/tagged.rs`   | Moves   | `interface/document/tagged.rs`                    | `document: decode`   |

Parts:
- `types/src/lib.rs`: `adt_const_params` and `default_field_values` of its feature line join `document/lib.rs`
- `types/src/identity.rs`:
  - `Name`, `Domain`, `Host`, `Key`, `Folder`, `VariableName`, `ContainerVariable` and their validators -> `document/names.rs`
  - `text!`, `PYTHON_KEYWORDS`, `labelled`, `doubled`, `dotted`, `literal!` -> `document/names.rs`
  - `LABEL_LENGTH`, `DOMAIN_LENGTH`, `name_pattern`, `domain_pattern` -> `document/names.rs` at `pub(crate)`, read by `identity` and `refusal`
  - `Kind`, `Id`, `field!`, `ZoneId`, `ProcessReference`, `Owner`, `Thing`, `reserved`, `LOCAL` -> `document/identity.rs`
  - `Part` -> `document/category.rs`, beside `From<Part> for Category`
  - `EngineRole`, `ENGINE_ROLE_SUFFIX`, `engine_role`, `suffix` -> `document/members/postgres.rs`
- `types/src/registry.rs`:
  - `Registry`, `registered`, `From<&Reference> for Registry`, `HUB_KEY` as `pub` -> `document/registry.rs`
  - `DOCKER_AUTH_CONFIG` -> `document/registry.rs`, the variable name `cli` reads as an argument
  - `Credential`, `AuthConfig` with its `FromStr` -> `image/registry.rs`, the residual `types` root holding them through step 8
  - `Unpaired` -> `image/registry.rs`, a cloneable detail enum
  - `AuthConfigError` -> `image/registry.rs`, cloneable, holding `Unread` and `Refused` with its keyed `NEVec`
  - `ImageError::Credentials(Box<AuthConfigError>)` holds the decode failure, and `Unsigned` takes the decoded result by value

### [02.2]-[DOCUMENT]

| [INDEX] | [CURRENT]                     | [FATE] | [DESTINATION]                       | [TESTS]                  |
| :-----: | :---------------------------- | :----- | :---------------------------------- | :----------------------- |
|  [01]   | `document/Cargo.toml`         | Moves  | `interface/document/Cargo.toml`     | -                        |
|  [02]   | `document/src/lib.rs`         | Splits | Parts below                         | `document: decode`       |
|  [03]   | `document/src/app.rs`         | Splits | Parts below                         | `document: apps`         |
|  [04]   | `document/src/environment.rs` | Moves  | `interface/document/environment.rs` | `document: environments` |
|  [05]   | `document/src/local.rs`       | Moves  | `interface/document/local.rs`       | `document: local`        |
|  [06]   | `document/src/request.rs`     | Moves  | `interface/document/request.rs`     | `document: members`      |
|  [07]   | `document/src/slots.rs`       | Splits | Parts below                         | `document: vendors`      |

Parts:
- `document/src/lib.rs`: `Schema`, `Document`, `DocumentError`'s cases, `decoded`, `duplicates`, `unhonored`, `described!` -> `document/decode.rs`
- `document/src/lib.rs`: `DocumentError` stays in `lib.rs` beside the `mod` lines and the root `pub use` list
- `document/src/app.rs`: `variable` -> deleted, its readers calling `VariableName::from`, and the rest -> `document/app.rs`
- `document/src/slots.rs`:
  - `Network`, `Capacity`, `Zone`, `Bucket`, `stored`, `broken` -> `document/slots.rs`
  - `Member` -> `MemberOverride` in `document/members.rs`, `Rustfs` alone, its builder role and lowercase spelling kept
  - `MemberOverride` keeps the schema name `Member` by `#[schemars(rename)]`, so `zirbana.schema.json` stays byte-equal
  - `plan`'s `membered` maps a `MemberOverride` to the catalog `Member` at resolution

### [02.3]-[CATALOG]

| [INDEX] | [CURRENT]                         | [FATE]  | [DESTINATION]                                         | [TESTS]                 |
| :-----: | :-------------------------------- | :------ | :---------------------------------------------------- | :---------------------- |
|  [01]   | `catalog/Cargo.toml`              | Deleted | Rows join `document` and `image` by reader, at step 9 | -                       |
|  [02]   | `catalog/src/lib.rs`              | Splits  | Parts below                                           | `plan: instances`       |
|  [03]   | `catalog/src/postgres.rs`         | Moves   | `interface/document/members/postgres.rs`              | `document: members`     |
|  [04]   | `catalog/src/postgres.Dockerfile` | Moves   | `interface/document/members/postgres.Dockerfile`      | `image: member::docker` |
|  [05]   | `catalog/src/valkey.rs`           | Moves   | `interface/document/members/valkey.rs`                | `document: members`     |
|  [06]   | `catalog/src/seaweedfs.rs`        | Moves   | `interface/document/members/seaweedfs.rs`             | `document: members`     |
|  [07]   | `catalog/src/traefik.rs`          | Moves   | `interface/document/members/traefik.rs`               | `shares: traefik`       |
|  [08]   | `catalog/src/bases.rs`            | Splits  | Parts below                                           | `image: bases`          |
|  [09]   | `catalog/src/bases/closure.rs`    | Splits  | Parts below                                           | `image: bases`          |
|  [10]   | `catalog/src/bases/recipe.rs`     | Moves   | `containers/image/recipe.rs`                          | `image: bases`          |
|  [11]   | `catalog/src/bases/node.rs`       | Moves   | `containers/image/closure/node.rs`                    | `image: bases`          |
|  [12]   | `catalog/src/bases/python.rs`     | Moves   | `containers/image/closure/python.rs`                  | `image: bases::docker`  |
|  [13]   | `catalog/src/bases/dotnet.rs`     | Moves   | `containers/image/closure/dotnet.rs`                  | `image: bases::docker`  |
|  [14]   | `catalog/src/bases/rust.rs`       | Moves   | `containers/image/closure/rust.rs`                    | `image: bases`          |

Parts:
- `catalog/src/lib.rs`:
  - `Member`, `Property`, `Interface`, `Pin`, `Digests`, `MachineForm`, `Upload`, `secret`, `interface`, `ports` -> `document/members.rs`
  - `digest`, `pin`, `major`, `instance`, `form` -> `document/members.rs`
  - `tagged` -> `document/members.rs`, private, read by `major` alone
  - `Widening` -> `ClientType`, RFC 6749's word, `Use` -> `ServiceMode`, `Reach` -> `Routing`, in `document/members.rs`
  - Member modules stay `pub mod` namespaces, so `seaweedfs::REGION`, `postgres::LIMITS`, `traefik::FRONTS` keep their member's name
  - `Built` -> `ImageBuild` in `document/members.rs`, and `xtask`'s `bump.rs` reads the new identifier
  - `Unit` -> `Service` in `document/members.rs`, Compose's word for one container of a project
  - `Machine<U>` -> deleted for `NEVec<U>`: forms build `NEVec<Service>`, and `docker`'s `parts` returns `Vec<NEVec<Wanted>>`
  - `RUSTFS` -> `document/members/rustfs.rs`, `ZITADEL` -> `document/members/zitadel.rs`
  - `default_field_values` of its feature line stays in `document` and joins `image/lib.rs` (`recipe.rs`'s `Recipe`), beside `normalize_lexically`
- `catalog/src/bases.rs`:
  - `SOURCE`, `SOURCE_DATE_EPOCH`, `Base`, `Package`, `Dotnet`, `Crate`, `Files` -> `document/bases.rs`
  - `folder` -> `Base::folder` in `document/bases.rs`, as `app.rs` exports a `folder` of its own
  - `REPO`, `Build`, `Dockerfile`, `dockerfile`, `rebuild` -> `image/recipe.rs`
  - `DEBIAN` -> `image/closure.rs`
- `catalog/src/bases/closure.rs`:
  - `Pinned` -> `PackageManagerField`, and `Closure`, `Images`, `Evaluation`, `Input`, `closure`, `reading` -> `image/closure.rs`
  - `stated`, `joined`, `inside`, `nearest`, `rooted`, `present`, `reached` -> `image/closure.rs` at `pub(crate)`
  - `ClosureError`'s 14 variants -> `ImageError`, each language reader and test match rewritten to them
- `catalog/src/bases/dotnet.rs`: `Roll` -> `RollForward`, .NET's own name of the setting
- `catalog/src/bases/node.rs`, `dotnet.rs`: each reads its image's version from `oci-spec`'s tag through `nodejs-semver` or `semver`

### [02.4]-[PROVIDERS]

| [INDEX] | [CURRENT]                       | [FATE]  | [DESTINATION]                                | [TESTS]             |
| :-----: | :------------------------------ | :------ | :------------------------------------------- | :------------------ |
|  [01]   | `providers/Cargo.toml`          | Deleted | Rows already in `document`, at step 7        | -                   |
|  [02]   | `providers/src/lib.rs`          | Moves   | `interface/document/vendors.rs`              | `plan: instances`   |
|  [03]   | `providers/src/backblaze.rs`    | Moves   | `interface/document/vendors/backblaze.rs`    | `document: vendors` |
|  [04]   | `providers/src/cloudflare.rs`   | Splits  | Parts below                                  | `document: vendors` |
|  [05]   | `providers/src/digitalocean.rs` | Moves   | `interface/document/vendors/digitalocean.rs` | `document: vendors` |
|  [06]   | `providers/src/doppler.rs`      | Moves   | `interface/document/vendors/doppler.rs`      | `cli: plan`         |
|  [07]   | `providers/src/tailscale.rs`    | Moves   | `interface/document/vendors/tailscale.rs`    | `plan: secrets`     |

Parts:
- `providers/src/cloudflare.rs`:
  - `TOKEN`, `CREDENTIAL`, `Zone`, `R2` -> `document/vendors/cloudflare.rs`
  - `API`, `REGION`, `endpoint` -> `vendors/cloudflare.rs` at step 7, which deletes `providers`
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

- `resolver/src/lib.rs`: its feature line (`default_field_values`, `deref_patterns`, `type_changing_struct_update`) joins `plan/lib.rs`

### [02.6]-[STORE]

| [INDEX] | [CURRENT]               | [FATE]  | [DESTINATION]                       | [TESTS]                            |
| :-----: | :---------------------- | :------ | :---------------------------------- | :--------------------------------- |
|  [01]   | `store/Cargo.toml`      | Moves   | `reconciliation/state/Cargo.toml`   | -                                  |
|  [02]   | `store/src/lib.rs`      | Moves   | `reconciliation/state/lib.rs`       | -                                  |
|  [03]   | `store/src/bucket.rs`   | Splits  | Parts below                         | `state: bucket`, `bucket::account` |
|  [04]   | `store/src/error.rs`    | Splits  | Parts below                         | `state: file`                      |
|  [05]   | `store/src/exchange.rs` | Deleted | `reqwest` at each reader, at step 8 | -                                  |
|  [06]   | `store/src/file.rs`     | Splits  | Parts below                         | `state: file`                      |
|  [07]   | `store/src/record.rs`   | Moves   | `reconciliation/state/record.rs`    | `state: record`                    |

Parts:
- `store/src/bucket.rs`:
  - `Unit`, its `FromStr`, `ACCOUNT` -> `StateUnit` in `plan/address.rs`, as `plan`'s `Address` holds it
  - `Kept` -> `ObjectKind`, and `Holder`, `Lock`, `Store`, `SILENCE`, `object`, `bucket`, `reached`, `checked`, `locked` -> `state/bucket.rs`
  - `released`, `unlocked`, `sealed`, `opened`, `listed`, `sent`, `answered`, `tagged`, `holding`, `claimed`, `removed`, `got` -> `state/bucket.rs`
  - `sent` and `got` call `reqwest` with the 30-second answer and body bound `SILENCE` states, HTTPS alone
  - `r2`'s Cloudflare calls (`called`, `Answer`, `Problem`, `Identified`, the account and token reads) -> `vendors/cloudflare.rs`
  - `r2`'s bucket descriptor and its `reached` call -> residual `cli/src/commands/bootstrap.rs` at step 8, then `deployment/bootstrap.rs`
- `store/src/error.rs`:
  - `Stored` -> `StateLocation`, and `lost` with `StoreError`'s `Lost`, `Unread`, `Held`, `Changed`, `Unconditional` -> `StateError`
  - `Untagged`, `Answered`, `Unicode`, `Listing`, `Sealed`, `Seal`, `Io` -> `StateError` in `state/lib.rs`
  - `Exchanged` -> `StateError::Exchanged` over `reqwest::Error`, its timeout, connect, and body cases told apart by its own methods
  - `Token`, `Called`, `Cloudflare`, `Undecoded`, `Accounts` -> `VendorsError`'s variants over `Call::Cloudflare`, wrapped by residual `store` at step 7
  - `Bucket` -> `DeploymentError::BucketEndpoint`, held by residual `cli`'s error from step 8 to step 12
- `store/src/file.rs`:
  - `files`, `updated`, `created` -> `state/file.rs`
  - `written` -> deleted: each owner stages its own write as `written` does (parent creation, staged file, mode, file and folder sync)
  - Owners of that write are `state/file.rs`, `docker/download.rs`, `docker/deadline.rs`, `supervisor/control.rs`, `supervisor/trim.rs`
  - `image/snapshot.rs` and `image/closure.rs` also own one, and `trim.rs` truncates a log only after its rotated copy persists
  - Step 8 writes each of them, residual `drivers` sites included, as no residual reads `state`'s former `written`
  - Step 8 points `tests/src/files.rs`' midstream case at residual `drivers`' `installed`, and step 9 at `docker`'s
- `store/src/record.rs`:
  - `Share` -> `ShareCredentials`, `Holds` -> `CredentialKind`, `Part` -> `CredentialRequest`, the serialized state unchanged
  - `ported` and `Replaced` stay in `state` through C2, and D09 moves the allocator to `docker/ports.rs` over projected assignments

### [02.7]-[EXECUTOR]

| [INDEX] | [CURRENT]             | [FATE]  | [DESTINATION]                       | [TESTS]            |
| :-----: | :-------------------- | :------ | :---------------------------------- | :----------------- |
|  [01]   | `executor/Cargo.toml` | Deleted | Rows join `deployment`              | -                  |
|  [02]   | `executor/src/lib.rs` | Moves   | `reconciliation/deployment/walk.rs` | `deployment: walk` |

- `executor/src/lib.rs`: at step 9 its `applied` runs `image`'s acquisitions before the first container wave, `Change::Pull` gone
- Its `applied`, `carried`, and their callers (`up`, `apply`, `plan`, the fixture) take `Vec<Image>` with routes beside `Steps`
- `walk.rs` names them `walk` and `start_guest`, apart from `apply.rs`' and `shares.rs`' entries

### [02.8]-[DRIVERS]

| [INDEX] | [CURRENT]                           | [FATE]  | [DESTINATION]                              | [TESTS]                                  |
| :-----: | :---------------------------------- | :------ | :----------------------------------------- | :--------------------------------------- |
|  [01]   | `drivers/Cargo.toml`                | Deleted | Rows join each crate by reader, at step 12 | -                                        |
|  [02]   | `drivers/src/lib.rs`                | Splits  | Parts below                                | -                                        |
|  [03]   | `drivers/src/error.rs`              | Splits  | Parts below                                | -                                        |
|  [04]   | `drivers/src/docker.rs`             | Splits  | Parts below                                | `docker: observation::docker`            |
|  [05]   | `drivers/src/docker/access.rs`      | Moves   | `containers/docker/access.rs`              | `docker: access::lima`, `access::inside` |
|  [06]   | `drivers/src/docker/context.rs`     | Moves   | `containers/image/closure.rs`              | `image: bases::docker`                   |
|  [07]   | `drivers/src/docker/guest.rs`       | Moves   | `containers/docker/guest.rs`               | `docker: guest`, `guest::lima`           |
|  [08]   | `drivers/src/docker/probe.rs`       | Moves   | `containers/docker/probe.rs`               | `docker: probe::docker`                  |
|  [09]   | `drivers/src/docker/registry.rs`    | Moves   | `containers/image/registry.rs`             | `image: registry::remote`                |
|  [10]   | `drivers/src/docker/solve.rs`       | Moves   | `containers/image/solve.rs`                | `image: solve::docker`, `solve::remote`  |
|  [11]   | `drivers/src/docker/sweep.rs`       | Splits  | Parts below                                | `docker: sweep`, `deadline::docker`      |
|  [12]   | `drivers/src/fetch.rs`              | Splits  | Parts below                                | `docker: guest::macos`                   |
|  [13]   | `drivers/src/git.rs`                | Moves   | `containers/image/snapshot.rs`             | `image: snapshot`                        |
|  [14]   | `drivers/src/machine.rs`            | Splits  | Parts below                                | `deployment: baseline::lima`             |
|  [15]   | `drivers/src/registry.rs`           | Moves   | `containers/image/registry/manifest.rs`    | `image: registry`, `registry::account`   |
|  [16]   | `drivers/src/secrets.rs`            | Moves   | `integrations/vendors/doppler.rs`          | `deployment: plan::account`              |
|  [17]   | `drivers/src/share.rs`              | Splits  | Parts below                                | `shares: postgres::docker`               |
|  [18]   | `drivers/src/share/postgres.rs`     | Splits  | Parts below                                | `shares: postgres::docker`               |
|  [19]   | `drivers/src/share/seaweedfs.rs`    | Splits  | Parts below                                | `shares: seaweedfs::docker`              |
|  [20]   | `drivers/src/share/traefik.rs`      | Deleted | `docker/file.rs`, see parts                | `shares: traefik`                        |
|  [21]   | `drivers/src/share/valkey.rs`       | Moves   | `reconciliation/shares/valkey.rs`          | `shares: valkey::docker`                 |
|  [22]   | `drivers/src/ssh.rs`                | Splits  | Parts below                                | `ssh: connection::lima`                  |
|  [23]   | `drivers/src/supervisor.rs`         | Splits  | Parts below                                | `supervisor: launchd::macos`             |
|  [24]   | `drivers/src/supervisor/launchd.rs` | Moves   | `hosts/supervisor/launchd.rs`              | `supervisor: launchd::macos`             |
|  [25]   | `drivers/src/supervisor/systemd.rs` | Moves   | `hosts/supervisor/systemd.rs`              | `supervisor: systemd::inside`            |

Parts:
- `drivers/src/lib.rs`:
  - `locked`, `tried`, `opened` -> deleted: each owner (`deployment`, `session`, the docker guest) opens its lock file as they do
  - Each owner keeps parent creation, an open with no truncation, the lock on a blocking task, shared and exclusive kinds, `WouldBlock`
  - Live readers (`guest_starts_under_its_home.rs`, `lima_alone_runs_docker.rs`) open the lock with `fs_err` at step 12, `live-tests` kept
  - Its feature line splits by reader: `error_reporter` to `ssh`, `image`, and `deployment`, `impl_trait_in_assoc_type` to `image`
  - `nonpoison_mutex` and `sync_nonpoison` to each crate whose moved code holds a non-poisoning lock, checked by `rustc`'s `unused_features`
- `drivers/src/error.rs`, each variant joining every crate whose moved code raises it:
  - `DockerError`: `Docker`, `Outdated`, `Allocated`, `Unanswered`, `Ported`, `Nameless`, `Unreached`, `Stopped`, `Denied`, `Unready`
  - `DockerError`: `Unrun`, `Exited`, `Signalled`, `Stalled`, `Unread`, `Redirected`, `Mismatch`, `Unpacked`, `Headerless`
  - `DockerError`: `Sent`, `Answered`, `Io`, `InvalidSearchPath` (the `JoinPathsError`), `NonUtf8Path`
  - `DockerError`: the `Unready` enum, `STARTS`, `classified` as `pub`, `exited`, `ended`, `From<bollard::errors::Error>`, `Refused`
  - `DockerError::Denied` holds `GroupRefusal` (`Unlisted`, `Grouped`, `Group`, `Nul`) in place of `Box<PlanError>`
  - Each `Sent` holds `reqwest::Error`: a request built wrong exits `Software`, a lost or refused transport `Unavailable`
  - Private format helpers (`answered`, `held`) go inline into their variant's message, clear of the root `pub use` names
  - `ImageError`: `Registry`, `Moved`, `Unreproduced`, `Misdigested`, `Unsolved`, `Unsnapped`, `Git`, `Dated`, `Request`, `ended`
  - `ImageError`: `Exchange`, `Answered`, `Stalled`, `Undecoded`, `Headerless`, `Sent`, `Unrun`, `Exited`, `Modified`, `Io`
  - Snapshot refusal enum `Unbuilt` -> `SnapshotRefusal`, apart from `ImageError::Unbuilt { platform }`
  - `ImageError::registry` classifies `bollard`'s failures through `docker`'s `pub` `classified`, held as `Docker(DockerError)`
  - `ImageError`: `Unanswered`, `Ported`, `Signalled`, `Refused`, `Docker(DockerError)`, `unsnapped`, `answered`, `registry`
  - `SshError`: `HostKey`, `Login`, `Forward`, `Unended`, `Ssh`, `Exited`, `Signalled`, `Stalled`, `Unforwarded`, `ChannelOpen`, `From<russh::Error>`
  - `SshError`'s `Exited` and `Signalled` hold the host as a field, and `At` leaves `ssh`
  - `At`'s `Here` and `Container` go to `DockerError` and `ImageError`, and `SupervisorError` holds `Endpoint`'s `Here` or host
  - `SupervisorError`: `Missed`, `Unrun`, `Exited`, `Signalled`, `Undigested`, `Connect`, `Ssh(SshError)`, `Request`, `Exchange`
  - `SupervisorError`: `Answered`, `Stalled`, `Undecoded`, `Io`, `NonUtf8Path`, `Refused`, and `ended`
  - `MachineError`: `Ssh(SshError)`, `Docker(DockerError)`, as `machine/baseline.rs` raises nothing else
  - `SharesError`: `Options`, `Unkept`, `Keyless`, `Unshared`, `Version`, `Work`, `Postgres`, `Valkey`, `Bucket`, `Text`, `Folder`
  - `SharesError`: `Connect`, `Request`, `Sent`, `Answered`, `Stalled`, `Undecoded`, `Unparsed`, `Refused`, `Io` of the migration files
  - `VendorsError`: `Token`, `Request`, `Sent`, `Answered`, `Undecoded`, `Accounts`, one each over a `Call` of `Cloudflare { path }` or `Doppler`
  - `Call` -> each variant to the error of its owner, `Command` to `image` and `supervisor`, `Probe` to `shares` and `supervisor`
  - `From<E> for NEVec<E>` (`error.rs:272-274`) -> one per crate error
  - `docker`, `image`, `machine`, `supervisor` each hold `Ssh(SshError)`, and `docker` keeps recovering it from `bollard`'s `io::Error`
  - That recovery reads the `io::Error`'s inner error as `error.rs:276-290` does, and the late SSH failure receiver stays with `opened`
  - Command, status, and body formatting (`error.rs:250-301`) goes with the variants printing it, in each crate holding them
  - `Plan(Box<PlanError>)` -> deleted: each reader converts a lower crate's error into its own variant, no `DriverError` wrapper
  - `Refused` variants hold each crate's accumulated `NEVec<Refusal>`, which `PlanError::Refused` held for `docker`, `supervisor`, `shares`
  - Each crate's `From<..> for ExitCode` keeps the exit category `cli/src/error.rs` gives its variants
- `drivers/src/docker.rs`:
  - `HOST_NAME`, `Reach` as `Transport`, `Docker`, `with_timeout`, `reached`, `dialed`, `local`, `transported` -> `docker/endpoint.rs`
  - `opened`, `Transport`, `Docker::transport`, `HOST_NAME` -> `pub` in `docker/endpoint.rs`, read by `image`'s solve, the late SSH failure kept
  - `gone`, `warned`, `discarded` -> `pub` in `docker/convergence.rs`, read by `image`'s closure readings
  - `daemon` -> `observe_daemon` in `docker/endpoint.rs`
  - `filters`, `identified`, `listed_volumes` -> `docker/convergence.rs`, and `hashed` (an OCI digest) -> `image/solve.rs`
  - `inspected` -> `inspect_container`, `observed` -> `observe_project`, `changed` without `Change::Pull` -> `docker/convergence.rs`
  - `archived`, `read`, `written` -> `docker/file.rs`, each `pub`, read by `image`'s closure reading and by `deployment`
  - `spelled`, `pulled`, the `Change::Pull` arm of `changed` -> `image/acquisition.rs`, over `docker`'s `pub` endpoint
- `drivers/src/docker/sweep.rs`:
  - `held`, `renewed` -> `docker/deadline.rs`
  - `observed` -> `observe_expiry`, and `cleared`, `removed`, `emptied`, `each` -> `docker/sweep.rs`
- `drivers/src/docker/guest.rs`: `observed` -> `observe_guest`, and its `PATH` failure -> `DockerError::InvalidSearchPath`
- `drivers/src/docker/registry.rs`: `served` -> `serve_registry`, acquiring the registry's and the probe's images before `docker`'s `changed`
- `drivers/src/docker/registry.rs`: `got`, which calls `fetch::exchanged`, takes `reqwest` at step 9, media types and diagnostics kept
- `drivers/src/fetch.rs`:
  - `Packed`, `fetched`, `installed` -> `docker/download.rs` over `reqwest`, its staged write kept, `machine` calling it
  - `fetched`'s redirect handling and `Headerless` refusal keep their behavior under `reqwest`'s redirect policy
  - `exchanged` -> `supervisor/probe.rs`, HTTP over a local or SSH channel stream through `hyper`
- `drivers/src/git.rs`: `Entered` -> `ChangedPath` with `Blob` and `Gitlink`, `Served` -> `RepositoryServer`, `served` -> `serve_repository`
- `drivers/src/machine.rs`:
  - Docker's install, its service start, its group, and the reconnect -> `docker/access.rs`, beside the local install
  - Baseline order and Git's install -> `machine/baseline.rs`, calling `docker/access.rs`
- `drivers/src/registry.rs`: `read` calls `reqwest` at step 8, its media types, loopback transport, timeout, and diagnostics kept
- `drivers/src/secrets.rs`: its Doppler call on `reqwest`, its timeout and status diagnostics kept
- `drivers/src/share.rs`:
  - `Procedure` with its `TryFrom<Member>`, `Steps`, `TIMEOUT` -> `shares/procedure.rs`
  - `planned` and `carried` (the dispatch over `Docker`, `Project`, and the record) -> `deployment/shares.rs`, residual until step 12
  - `Instance` -> `shares/procedure.rs` as a validated input: endpoints, administrator credentials, share credentials, held spellings
  - Its endpoints hold resolved ports, so `Instance::port`'s `Unported` refusal stays with `deployment`, which resolves them
  - `container` -> `deployment/shares.rs`, the one site naming a share's container
- `drivers/src/share/postgres.rs`:
  - `SUPERUSER`, `Address`, `planned`, `carried`, `read`, `connected`, `administered`, `issued`, `refused` -> `shares/postgres/server.rs`
  - `Template`, `Fixture`, `templated`, `fixed`, `numbered` -> `shares/postgres/fixture.rs`, each taking the validated input
  - `Session::Limits` arm and the `LIMITS` read -> `shares` renders the limits bytes from the bytes held
  - `docker/file.rs` reads, compares, writes, and signals (`SIGHUP` to the pooler), `deployment` ordering it where `carried` did
- `drivers/src/share/traefik.rs`: `planned`, `carried` -> `docker/file.rs` comparing and writing the routers file `shares` renders
- `drivers/src/share/seaweedfs.rs`: its calls on `reqwest` at step 6 over SeaweedFS's local HTTP, and the rest -> `shares/seaweedfs.rs`
- `drivers/src/share/valkey.rs`: its `redis::acl::Rule` written qualified beside `planner`'s `Rule`, both conversions kept
- `drivers/src/ssh.rs`:
  - `Machine` -> `Connection`, `Remote` -> `Handler` with its `client::Handler`, `connected`, `again`, `connecting` -> `ssh/connection.rs`
  - `RAISED` as `pub`, `STAGED`, `Ran` -> `CommandOutput`, `ran`, `succeeded`, `written` -> `ssh/exec.rs`
  - `dial_stdio` -> `exec_stdio(connection, command)` in `ssh/exec.rs`: a stream and its late `SshError` receiver, no `russh` type
  - `docker/endpoint.rs`' `opened` calls `exec_stdio` with `docker system dial-stdio`, so `russh` stays in `ssh` alone
  - `spoken`, `spelled` -> deleted, each boundary quoting through `shlex` and building through `std::process::Command`
  - `forwarded`, `direct` as `pub` -> `ssh/forward.rs`, `direct` returning a stream and classifying `ChannelOpenFailure` as `SshError`
  - `Connection` exposes `host` and `user` as methods, read by `docker/access.rs`, `machine`, and `supervisor`
- `drivers/src/supervisor.rs`:
  - `On` -> `Endpoint`, ARCHITECTURE [02.2]'s word for where an operation runs, which D05 rebuilds in `plan`, and `observed`, `timed`, `found`, `changed`, `placed`, `digested`, `contents`, `os` -> `supervisor/control.rs`
  - `shown` -> `read_status`, and `hashed`, `named`, `entries`, `laid`, `wrote`, `removed`, `command`, `ran` -> `supervisor/control.rs`
  - `succeeded`, `failed`, `at` -> `supervisor/control.rs`
  - `answered` -> `supervisor/probe.rs`
  - `held` and `tidied` of copies, jobs, and logs -> `supervisor/trim.rs`
  - `held` and `tidied` of snapshots, `walked`, `staged`, `standing` -> `image/snapshot.rs`
  - `held` and `tidied` of roots and `rooted` -> `deployment/housekeeping.rs`, as `app_file.rs` writes the roots and `fixture.rs` reads them
  - `image/snapshot.rs` lists its own folders, missing folders, metadata errors, and timestamps handled as `entries` does

### [02.9]-[PLANNER]

| [INDEX] | [CURRENT]                           | [FATE]  | [DESTINATION]                                 | [TESTS]                 |
| :-----: | :---------------------------------- | :------ | :-------------------------------------------- | :---------------------- |
|  [01]   | `planner/Cargo.toml`                | Deleted | Rows join each crate by reader, at step 13    | -                       |
|  [02]   | `planner/src/lib.rs`                | Splits  | Parts below                                   | -                       |
|  [03]   | `planner/src/error.rs`              | Splits  | Parts below                                   | -                       |
|  [04]   | `planner/src/docker.rs`             | Splits  | Parts below                                   | `docker: body`, `parts` |
|  [05]   | `planner/src/docker/access.rs`      | Moves   | `containers/docker/access.rs`                 | `docker: access`        |
|  [06]   | `planner/src/docker/deadline.rs`    | Moves   | `containers/docker/deadline.rs`               | `docker: deadline`      |
|  [07]   | `planner/src/docker/guest.rs`       | Splits  | Parts below                                   | `docker: guest`         |
|  [08]   | `planner/src/docker/probe.rs`       | Moves   | `containers/docker/probe.rs`, see parts       | `docker: probe`         |
|  [09]   | `planner/src/docker/registry.rs`    | Moves   | `containers/image/registry/authentication.rs` | `image: registry`       |
|  [10]   | `planner/src/folder.rs`             | Moves   | `reconciliation/plan/folder.rs`, see parts    | `plan: homes`           |
|  [11]   | `planner/src/machine.rs`            | Moves   | `hosts/machine/baseline.rs`                   | `machine: baseline`     |
|  [12]   | `planner/src/plan.rs`               | Splits  | Parts below                                   | `deployment: report`    |
|  [13]   | `planner/src/proxy.rs`              | Splits  | Parts below                                   | `shares: traefik`       |
|  [14]   | `planner/src/session.rs`            | Splits  | Parts below                                   | `session: labels`       |
|  [15]   | `planner/src/share.rs`              | Splits  | Parts below                                   | `shares: postgres`      |
|  [16]   | `planner/src/supervisor.rs`         | Splits  | Parts below                                   | `supervisor: daemon`    |
|  [17]   | `planner/src/supervisor/launchd.rs` | Moves   | `hosts/supervisor/launchd.rs`                 | `supervisor: launchd`   |
|  [18]   | `planner/src/supervisor/systemd.rs` | Moves   | `hosts/supervisor/systemd.rs`                 | `supervisor: systemd`   |
|  [19]   | `planner/src/tend.rs`               | Splits  | Parts below                                   | `docker: sweep`         |
|  [20]   | `planner/src/variables.rs`          | Splits  | Parts below                                   | `plan: connection`      |

Parts:
- `planner/src/docker/probe.rs`: `PIN` and `DIGEST` -> `pub`, read by `image`'s acquisition of the probe's image
- `planner/src/folder.rs`: `digest` -> `pub`, read by the timer's label, and `Home` -> `EngineHome`
- `planner/src/lib.rs`: `default_field_values`, `deref_patterns`, `iter_next_chunk` join each crate whose moved code reads them
- `planner/src/error.rs`:
  - `PlanError` with `Refused`, `Unported`, `Unrecorded`, `Unlogged`, `Unvalued`, `Unhomed` -> `plan/lib.rs`
  - Residual `planner` keeps its own error enum of the variants not yet moved, each step taking its variants out, until step 13
  - `Held`, `Holder`, `held`, `Home`, `Listed`, `Unlisted`, `Grouped`, `Group`, `Nul`, `Platformless`, `Gateway` -> `DockerError`
  - `Bridgeless`, `Hash`, `Time`, `Instant`, `Unported` -> `DockerError`, and `Path { path }` -> `NonUtf8Path` in each raising crate
  - `Unbuilt`, `Undigested`, `Unsigned`, `Untunnelled` -> `ImageError`, `Unsigned` holding `Box<AuthConfigError>` by value
  - `Status`, `Broken` -> `SupervisorError`, and `Toml` -> `SharesError`
- `planner/src/docker.rs`:
  - `Store`, `SOCKET`, `FORWARDED`, `Gateway`, `Daemon`, `endpoint`, `gateway`, `allocated`, `outdated` -> `docker/endpoint.rs`
  - `daemon` -> `Daemon::from_observation` in `docker/endpoint.rs`
  - `Label`, `HELPER`, `HELPER_WITHIN`, `Project`, `project`, `name`, `network`, `helper_labels`, `unit` -> `docker/project.rs`
  - `containers`, `config_hash`, `labelled` -> `docker/project.rs`
  - `Gate`, `Wanted`, `Formed`, `helper`, `log_config`, `wanted`, `parts`, `published`, `created` -> `docker/container.rs`
  - `suffixed`, `resources!`, `cleared`, `updated` -> `docker/container.rs`, `created` as `pub`
  - `registry` (the registry's container) -> `image/registry.rs`, building its body through `docker`'s `created`
  - `Wanted` holds an `ImageSelector`: a registry reference or a local image ID, beside the expected digest, as `docker.rs:400-418` chooses
  - `wanted`, `created`, `parts`, and `registry` take that selector, `registry` no longer calling `referenced(PIN, DIGEST)`
  - `parts`' alias, assigned-port, and duplicate-port checks -> `fronts` in `docker/container.rs`, returning `plan`'s `Front` values
  - `fronts` keeps every refusal together, and `parts` takes the flags and the whole `Upload` (path, owner, bytes) the renderer gave
  - `Observed` -> `ProjectObservation`, and `Change` without `Pull`, `Steps`, `planned` without its pulls -> `docker/convergence.rs`
  - `named` and `inspected` as `container_labels` -> `docker/convergence.rs`
  - `Image`, `Undigest`, `image`, `images`, `carries`, `referenced`, `digested`, `stored` -> `image/acquisition.rs`
  - `Route` -> `ImageSource`, `Signer` -> `RegistryAuth`, `Pull` with `Signed` as `Authenticated` -> `image/acquisition.rs`
  - Acquisition selection and its dedup over created and recreated containers, the probe's image among them -> `image/acquisition.rs`
  - `tunnelled`, the registry's pin, and its acquisition -> `image/registry.rs`, the registry whole in `image`
  - `deployment` joins acquisition failures with `fronts`' and `parts`' refusals before it renders, every failure reported together
- `planner/src/docker/guest.rs`: `NAME` -> `GUEST` in `plan/folder.rs`, which names the guest's folder, and the rest -> `docker/guest.rs`
- `planner/src/proxy.rs`:
  - `Front` -> `plan/connection.rs`, the alias and port of a proxied instance `docker` and `shares` both read
  - `fronted`, `routers`, and their records -> `shares/traefik.rs`, `fronted` as `pub`, at step 6
- `planner/src/plan.rs`:
  - `Thing`, `Act`, `Runs`, `Plan`, `Local`, `Row`, `Said`, `Copies`, `Rows`, `rows`, `placed` -> `deployment/report.rs`
  - Their `Display` and `Serialize` stay with them, and the report prints `image`'s acquisitions in place of `Change::Pull`
  - `Install`, `installed` -> `supervisor/timer.rs`
  - `unheld` -> `plan/secrets.rs`
- `planner/src/session.rs`:
  - `Label`, `FIXTURE` as `pub` -> `document/session.rs`, as `docker`'s `Project::Fixture` and `HoldParams` hold `Label`
  - `Hold`, `Counts`, `label`, `waits` -> `session/labels.rs`
  - `fixture_owner` -> `deployment/fixture.rs`, its one reader
- `planner/src/share.rs`:
  - `Login`, `IDLE`, `Row`, `Home`, `Capacity`, `Server`, `Observed`, `Database`, `Work`, `Bound`, `Step` -> `shares/postgres.rs`
  - `worked`, `senders`, `roles`, `sql`, `structure_hash`, `planned` -> `shares/postgres.rs`
  - `migrator`, `mover` -> deleted, readers calling `engine_role` with the `EngineRole` they named
  - `FIXTURE_REPLICAS`, `template` -> `shares/postgres/fixture.rs`
  - `Access`, `Rule`, `Held`, `Acl`, `rules`, `users` -> `shares/valkey.rs`
  - `Status`, `Kept`, `Objects`, `Identity`, `Action`, `policy`, `actions` -> `shares/seaweedfs.rs`
  - `Wanted` -> `shares/procedure.rs`
- `planner/src/supervisor.rs`:
  - `Kind`, `State`, `Change`, `File`, `Act`, `Status`, `Shown`, `Observed`, `Filed`, `own`, `prefixed`, `folder` -> `supervisor/daemon.rs`
  - `filed`, `uploaded`, `files`, `located`, `disabled`, `labels`, `planned`, `decided`, `parsed`, `bounded`, `text` -> `supervisor/daemon.rs`
  - `shown` -> `decode_status` in `supervisor/daemon.rs`, its tests calling the new name
  - `tend` as `housekeeping`, `timer` -> `supervisor/timer.rs`, the installed label text `zirbana.tend.<digest>` unchanged in C2
  - `OWN` -> `plan/folder.rs`, and `path` -> `Os::default_path` in `document/host.rs`
- `planner/src/tend.rs`:
  - `Observed` -> `SweepObservation`, and `Sweep`, `filters`, `renewing`, `swept`, `ending` -> `docker/sweep.rs`
  - `Held` and `Trim` of copies, jobs, and logs, their part of `trimmed`, `daemon` -> `supervisor/trim.rs`
  - `Entry`, `Held` and `Trim` of snapshots, `trimmed`'s `ended` -> `image/snapshot.rs`, and those of roots -> `deployment/housekeeping.rs`
  - `MINUTES` -> `HOUSEKEEPING_MINUTES` in `plan/keep.rs`, the period the timer, sweep, and trims read
- `planner/src/variables.rs`:
  - `Connection`, `Credential`, `Serving`, `needed`, `connected`, `outputs`, `homed` -> `plan/connection.rs`
  - `local_telemetry` -> `deployment/exec.rs`, its one reader

### [02.10]-[CLI]

| [INDEX] | [CURRENT]                             | [FATE]  | [DESTINATION]                                   | [TESTS]                           |
| :-----: | :------------------------------------ | :------ | :---------------------------------------------- | :-------------------------------- |
|  [01]   | `cli/Cargo.toml`                      | Splits  | Parts below                                     | -                                 |
|  [02]   | `cli/src/main.rs`                     | Moves   | `interface/cli/main.rs`                         | `cli: plan`, `unlock`             |
|  [03]   | `cli/src/commands.rs`                 | Deleted | `mod` lines of `deployment` and `session`       | -                                 |
|  [04]   | `cli/src/error.rs`                    | Splits  | Parts below                                     | `cli: plan`, `unlock`             |
|  [05]   | `cli/src/host.rs`                     | Splits  | Parts below                                     | `cli: plan`                       |
|  [06]   | `cli/src/local.rs`                    | Splits  | Parts below                                     | `deployment: apply::docker`       |
|  [07]   | `cli/src/resources.rs`                | Moves   | `reconciliation/deployment/app_file.rs`         | `deployment: app_file`            |
|  [08]   | `cli/src/resources/cargo.rs`          | Moves   | `reconciliation/deployment/app_file/cargo.rs`   | `deployment: app_file`            |
|  [09]   | `cli/src/commands/apply.rs`           | Moves   | `reconciliation/deployment/apply.rs`            | `deployment: apply::docker`       |
|  [10]   | `cli/src/commands/emit.rs`            | Moves   | `interface/cli/emit.rs`                         | `cli: emit`                       |
|  [11]   | `cli/src/commands/exec.rs`            | Moves   | `reconciliation/deployment/exec.rs`             | `deployment: exec`                |
|  [12]   | `cli/src/commands/plan.rs`            | Splits  | Parts below                                     | `deployment: plan`                |
|  [13]   | `cli/src/commands/probe.rs`           | Deleted | `cli/main.rs` calling `supervisor`'s `answered` | `supervisor: probe`               |
|  [14]   | `cli/src/commands/session.rs`         | Splits  | Parts below                                     | `session: serve::docker`          |
|  [15]   | `cli/src/commands/session/fixture.rs` | Splits  | Parts below                                     | `session: fixtures::docker`       |
|  [16]   | `cli/src/commands/tend.rs`            | Moves   | `reconciliation/deployment/housekeeping.rs`     | `deployment: housekeeping::macos` |
|  [17]   | `cli/src/commands/unlock.rs`          | Moves   | `reconciliation/deployment/unlock.rs`           | `deployment: unlock`              |
|  [18]   | `cli/src/commands/up.rs`              | Moves   | `reconciliation/deployment/up.rs`               | `deployment: up::docker`          |

Command logic moving to `deployment` takes a decoded `Document` and plain host values, and its app file operation returns the paths it wrote for `up`'s report: `emitted` and its `Written` source map stay in `cli`, `deployment` returns typed refusals with their environment, and `cli` attaches each refusal's site.

Names in `deployment`'s root `pub use` list stay apart:
- Each command's `run` takes its command's verb: `plan`, `apply`, `up`, `exec`, `unlock`, and `sweep` for housekeeping
- `fixture.rs`' `started` and `released` -> `start_fixture` and `release_fixture`
- `shares.rs`' dispatch -> `plan_shares` and `apply_shares`
- `reconciliation/shares` keeps `postgres`, `valkey`, `seaweedfs`, and `traefik` as `pub mod` namespaces, each member's `planned` and `carried` in its own

Parts:
- `cli/Cargo.toml`, each row joining every crate whose moved code names it:
  - `cli`: `[[bin]] name = "zirbana" path = "main.rs"`, `clap`, `clap-verbosity-flag`, `sysexits`, `tracing-subscriber`, `tempfile`
  - `cli`: `rustix`, `serde`, `serde_json`, `serde_path_to_error`, `nonempty-collections`, `itertools`, `thiserror`, `tokio`, `fs-err`
  - `cli`: `derive_more`, `secrecy`, `jiff`
  - `deployment`: `cargo_metadata`, `sysinfo`, `secrecy`, `futures`, `fs-err`, `jiff`, `rand`, `serde_jcs`, `serde_json` with `raw_value`
  - `deployment`: `tokio-util`, `tracing`, `rustix` with `pty` and `termios`, `tempfile`, `tokio`, `thiserror`, `sysexits`
  - `deployment`: `nonempty-collections`, `itertools`, `derive_more`, `serde`, `serde_path_to_error`, `jsonrpsee-types`
  - `deployment` also takes `bytesize` and `shlex` (`report.rs`), `rusty-s3`, `hmac-sha256`, `hex` (`bootstrap.rs`)
  - `session`: `jsonrpsee-types`, `rustix` with `process`, `sysinfo`, `tokio-util`, `derive_more`, `futures`, `tokio`, `hmac-sha256`, `hex`
  - `session`: `fs-err`, `serde`, `serde_json` with `raw_value`, `tracing`, `thiserror`, `sysexits`, `secrecy`, `nonempty-collections`
  - Each row joins a crate only where its moved code names it, which `cargo shear` checks at the gate
- `cli/src/main.rs`: `error_reporter` and `try_blocks` join `deployment` and `session`, beside `cli`'s own feature line
- `cli/src/error.rs`:
  - `Found`, `definitions`, `site`, `Program::{Runtime, Definition}`, `Operation::{Read, Start, Print, Regroup}` -> `CliError` in `cli/main.rs`
  - `EngineError`'s `Io`, `File`, `Log`, `Definitions`, `Failed`, `Unwritten`, `Unmapped`, `Shaped`, `Refused` -> `CliError`
  - `CliError` wraps `DeploymentError` and `SessionError` by `#[from]`, each crate mapping its own exit codes
  - `Unbucketed`, `Exchange`, `bucket`, `stranger`, the system crates' arms and exit mappings -> `DeploymentError`
  - `Absent`, `Unplaced`, `Encode`, `Secretless`, `Unshared`, `Formless`, `Undrawn`, `Stranger`, `Unset`, `Line` -> `DeploymentError`
  - `Fact::Memory`, `Operation::{Count, Lock, Connect, Output, Signal, Terminal, Run}` -> `DeploymentError`
  - `Placed` (user configuration, `DataErr`) and `Resources` (generator, `Software`) -> `DeploymentError`, their `place` and `write` text kept
  - `Bucket { backend, Unbucketed }` -> `DeploymentError::BucketPrerequisite`, its exit category kept apart from `BucketEndpoint`
  - `Unrooted` of `resources/cargo.rs` and `EngineError::Module` -> `DeploymentError` cases with their app and Cargo target
  - `Printed` and `printed` split by boundary: document output to `cli`, protocol answers to `session`, command lines to `deployment/host.rs`
  - `deployment` prints its mid-command lines (`plan`, `apply`, `up`) itself, flushing and the closed-pipe exit kept at each boundary
  - `Decode`, `Closed`, `Unserved`, `Unheld` (the session client's failures) -> `DeploymentError`
  - `stored` -> `DeploymentError`'s state failure, and the unlock hint naming `CARGO_BIN_NAME` -> `CliError`'s printing
  - `Fact::Process`, `Operation`'s `Detach`, `Files`, `Listen`, `Accept`, `Relay`, the server arms -> `SessionError`
  - `Locked`, `System { Process }`, `Unfixed`, `Unexposed`, `Line`, `Program::Runtime` -> `SessionError`
  - `SessionError` wraps `DeploymentError` by `#[from]`
- `cli/src/host.rs`:
  - `Home`, `Host` as clap arguments, `Scoped`, `Swept`, `normal`, `runtime` -> `cli/main.rs`, building the runtime of each command
  - `serve` and `attach` keep building their own runtime, `serve` answering a failed start on its line and `attach` ending by `shutdown_background`
  - Plain `Host` record `cli` builds from its arguments, `processors`, `unread`, `printed` -> `deployment/host.rs`
  - `SYSTEM` -> `document/host.rs`, beside `Os`
- `cli/src/local.rs`, each operation taking home, `PATH`, OS, credential values, daemons, and a bound in place of `Host`:
  - `needed` -> `docker/guest.rs`, and `docker` -> `docker/endpoint.rs`, each returning `DockerError`
  - `docker`'s re-run under `sg docker` returns the `Command` to run, and `cli` runs it by `exec`, `Operation::Regroup` staying in `CliError`
  - `pulls` -> `image/acquisition.rs`, returning `ImageError`
  - `install` -> `supervisor/timer.rs` returning `SupervisorError`, and `changes` -> `supervisor/control.rs` returning `NEVec<SupervisorError>`
  - `changes` keeps its refusal hook, a closure its caller passes
  - `steps`, `agent` -> `deployment/plan.rs`, each composing `docker` with `image` or `supervisor`
- `cli/src/commands/plan.rs`:
  - `Target`'s clap parser, `targeted` -> `cli/main.rs`, and its plain value -> `EnvironmentTarget` in `deployment/plan.rs`
  - `Mode`, `local`, `run` with `placed` -> `deployment/plan.rs`
  - `placed`'s store check (`r2`, `checked`) -> `deployment/bootstrap.rs`, over `vendors/cloudflare.rs` and `state`'s `reached`
- `cli/src/commands/session.rs`:
  - `ServeMethod`, `AttachMethod` -> `document/session.rs`
  - `Hold` -> `HoldParams` over a validated `Label`, `Release` -> `ReleaseParams`, `Fixed` -> `FixtureResult` in `document/session.rs`
  - Each wire record and its fields are `pub`, its `deny_unknown_fields` and serialized names kept
  - `Session`, `Served`, `waited` -> `cli/main.rs`, and `serve` takes home, `due`, and `idle` as values
  - `codec`, `held` with `parsed`, `connected`, `started` -> `deployment/session.rs`, the client `up` holds a label by
  - `held` and the server pick one versioned socket and lock path, each from its own `CARGO_PKG_VERSION`, equal by `version.workspace`
  - `VERSION`, `refusal`, `requested`, `decoded`, `response`, `internal`, `serve`, `served` -> `session/serve.rs`
  - `served`'s `Docker` reach and label removal stay in `session/serve.rs`, calling `docker`'s `local` and `removed`
  - `attach` -> `session/attach.rs`, and fixture start and release through `deployment/fixture.rs`
  - `locked` and `tried` calls -> the lock each owner opens, see [02.8]
- `cli/src/commands/session/fixture.rs`:
  - `Instance` -> `FixtureInstance`, `Asked` -> `FixtureParams` in `document/session.rs`, `pub` with serialized names and default kept
  - `Held` -> `FixtureLease`, and `cleared`, `started`, `released` -> `deployment/fixture.rs`, one orchestration with `up`

### [02.11]-[CODEGEN]

| [INDEX] | [CURRENT]                             | [FATE] | [DESTINATION]                               | [TESTS]             |
| :-----: | :------------------------------------ | :----- | :------------------------------------------ | :------------------ |
|  [01]   | `codegen/Cargo.toml`                  | Moves  | `interface/codegen/Cargo.toml`              | -                   |
|  [02]   | `codegen/src/lib.rs`                  | Splits | Parts below                                 | `codegen: app_file` |
|  [03]   | `codegen/src/error.rs`                | Moves  | `interface/codegen/lib.rs`                  | `codegen: builders` |
|  [04]   | `codegen/src/description.rs`          | Moves  | `interface/codegen/description.rs`          | `codegen: builders` |
|  [05]   | `codegen/src/description/read.rs`     | Moves  | `interface/codegen/description/read.rs`     | `codegen: builders` |
|  [06]   | `codegen/src/schema.rs`               | Moves  | `interface/codegen/schema.rs`               | `codegen: builders` |
|  [07]   | `codegen/src/csharp.rs`               | Moves  | `interface/codegen/csharp.rs`               | `codegen: app_file` |
|  [08]   | `codegen/src/rust.rs`                 | Moves  | `interface/codegen/rust.rs`                 | `codegen: app_file` |
|  [09]   | `codegen/src/python.rs`               | Moves  | `interface/codegen/python.rs`               | -                   |
|  [10]   | `codegen/src/python/builders.rs`      | Moves  | `interface/codegen/python/builders.rs`      | `codegen: builders` |
|  [11]   | `codegen/src/python/resources.rs`     | Moves  | `interface/codegen/python/app_file.rs`      | `codegen: app_file` |
|  [12]   | `codegen/src/python/types.rs`         | Moves  | `interface/codegen/python/types.rs`         | `codegen: builders` |
|  [13]   | `codegen/src/typescript.rs`           | Moves  | `interface/codegen/typescript.rs`           | -                   |
|  [14]   | `codegen/src/typescript/builders.rs`  | Moves  | `interface/codegen/typescript/builders.rs`  | `codegen: builders` |
|  [15]   | `codegen/src/typescript/resources.rs` | Moves  | `interface/codegen/typescript/resources.rs` | `codegen: app_file` |
|  [16]   | `codegen/src/typescript/tsconfig.rs`  | Moves  | `interface/codegen/typescript/tsconfig.rs`  | `codegen: app_file` |

Parts:
- `codegen/src/lib.rs`:
  - `IGNORE_FILE`, `IGNORE_TEXT` -> residual `cli/src/resources.rs` at step 3, then `deployment/app_file.rs`, the write policy its readers hold
  - `Read` -> `PropertyType`, `Valued` -> `PropertyBinding`, and their helpers -> `codegen/property.rs`, `lib.rs` keeping its error alone
- `codegen/src/error.rs`: `Fault` -> `FieldFault`, `Unbuilt` -> `BuilderFault`, `Unmade` -> `KindFault`, `Named` -> `NameFault`
- `codegen/src/error.rs`: `CodegenError` joins `lib.rs`, `ConfigError`'s variants joining it
- `CodegenError`'s `From<..> for ExitCode` gives `DataErr` to `Text`, `Options`, `Pyproject`, `Unresolved`, `Above`, `Roots`, `Circular`
- Generator variants `Shape`, `Field`, `Builder`, `Kind`, `Name`, `Format` take `Software`, as `cli/src/error.rs` gives today
- `codegen/Cargo.toml`: rows `zirbana-catalog` and `zirbana-types` leave for `zirbana-document`

### [02.12]-[WORKER]

| [INDEX] | [CURRENT]                      | [FATE] | [DESTINATION]                                  | [TESTS]                    |
| :-----: | :----------------------------- | :----- | :--------------------------------------------- | :------------------------- |
|  [01]   | `worker/Cargo.toml`            | Splits | Parts below                                    | -                          |
|  [02]   | `worker/src/lib.rs`            | Moves  | `background-work/worker/lib.rs`                | `worker: memory`           |
|  [03]   | `worker/src/error.rs`          | Moves  | `background-work/worker/lib.rs`                | `worker: postgres::docker` |
|  [04]   | `worker/src/decisions.rs`      | Moves  | `background-work/worker/decisions.rs`          | `worker: schedule`         |
|  [05]   | `worker/src/memory.rs`         | Moves  | `background-work/worker/memory.rs`             | `worker: memory`           |
|  [06]   | `worker/src/messages.rs`       | Moves  | `background-work/worker/messages.rs`           | `worker: messages`         |
|  [07]   | `worker/src/postgres.rs`       | Moves  | `background-work/worker/postgres.rs`           | `worker: postgres::docker` |
|  [08]   | `worker/src/task.rs`           | Moves  | `background-work/worker/task.rs`               | `worker: memory`           |
|  [09]   | `worker/migrations/5_work.sql` | Moves  | `background-work/worker/migrations/5_work.sql` | `worker: postgres::docker` |
|  [10]   | `worker/tests/main.rs`         | Moves  | `background-work/worker/tests/main.rs`         | Suite root                 |
|  [11]   | `worker/tests/cases.rs`        | Moves  | `background-work/worker/tests/cases.rs`        | `worker: cases`            |
|  [12]   | `worker/tests/memory.rs`       | Moves  | `background-work/worker/tests/memory.rs`       | `worker: memory`           |
|  [13]   | `worker/tests/messages.rs`     | Moves  | `background-work/worker/tests/messages.rs`     | `worker: messages`         |
|  [14]   | `worker/tests/schedule.rs`     | Moves  | `background-work/worker/tests/schedule.rs`     | `worker: schedule`         |

Parts:
- `worker/Cargo.toml`: C2 keeps it whole with `[lib] path = "lib.rs"`, its `[[test]]` target, and `[dev-dependencies]`
- W1 moves `tests/` to `tests/background-work/worker`, its manifest naming each crate its cases name (`serde`, `serde_json`, `thiserror`, `jiff`, `croner`, `schemars`)
- That suite states `postgres` and `schemars` features forwarding to `worker`'s, both on for workspace checks, each stable run naming its own
- W1 drops `worker`'s own `[[test]]` target and test rows, and the suite root holds one error enum, one conversion per source, no `Case` variant
- W1's PostgreSQL cases scope each lock and renewal observation to their own database or connection, the server being shared
- `worker/src/messages.rs`: `Time` -> `PositiveDuration`, its wire form unchanged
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

- `xtask/Cargo.toml` states `[lib] path = "lib.rs"` and `[[bin]] name = "xtask" path = "main.rs"`, as `.cargo/config.toml` runs it
- `xtask/src/lib.rs` calls `zirbana_types::read`: step 2 reads `zirbana_document::read` and drops `xtask`'s `zirbana-types` row
- `xtask/src/bump.rs` keeps a `.rs` file under a `src` component alone, so step 2 widens it to hand-written sources of `crates/`
- That walk skips each `tests` folder and each generated client, and reads `ImageBuild` where it read `Built`
- No `package.json`, `.csproj`, or `Directory.Build.props` names a crate path or a Cargo call

## [03]-[TESTS]

Suites sit at `tests/<category>/<crate>`, package `zirbana-<crate>-tests`. Crate tasks move kept cases there by R12, and C2 keeps the `tests` package with its imports rewritten and `tests/src/docker.rs` renamed `body.rs`.

Rules each later move follows:
- Typed engine failures stay in the suite owning them, and `zirbana-testing`'s one error holds engine-free setup failures alone
- Paths move with their consumers: shared definitions read `../../fixtures/definitions`, suite material `fixtures/<tree>` beside the suite
- `CARGO_MANIFEST_DIR` paths to `packages/` and `.venv` take the suite's depth, and conformance runs `insta::glob!` over definitions
- Snapshot `source` and `expression` metadata names the final assertion path, the golden text unchanged
- Each binary run reads the engine path `zirbana-testing-engine` states, as Cargo sets `CARGO_BIN_FILE_*` in the declaring package alone
- Codegen cases read `../../fixtures/tsconfig.json`, and the workspace's compiler and Python project from the root above `tests/`
- Each case file's `#![feature]` line joins its suite's `main.rs`, and its `#![cfg]` line becomes its `mod` line's
- Failures split by owner: process and environment failures in `zirbana-testing`, engine fixture and typed SSH sources in `zirbana-testing-engine`
- Assertion failures stay in the consuming suite, and a suite holding conversions from one source keeps one `#[from]` of it
- Cases matching `Change::Pull` (`docker.rs`, `parts.rs`, `executor.rs`, `plan_sees_a_hand_change.rs`) change at step 9 with it
- Container, volume, network, and wave assertions stay in `docker`, acquisition selection in `image`, acquisition-first runs in `deployment`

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
|  [12]   | `tests/src/commands/plan.rs`    | Splits  | Parts below  | Parts below              |
|  [13]   | `tests/src/commands/session.rs` | Splits  | Parts below  | Parts below              |
|  [14]   | `tests/src/commands/tend.rs`    | Splits  | Parts below  | Parts below              |
|  [15]   | `tests/src/commands/unlock.rs`  | Splits  | Parts below  | Parts below              |
|  [16]   | `tests/src/deadline.rs`         | Moves   | `docker`     | `deadline`               |
|  [17]   | `tests/src/docker.rs`           | Splits  | Parts below  | Parts below              |
|  [18]   | `tests/src/document.rs`         | Splits  | Parts below  | Parts below              |
|  [19]   | `tests/src/environments.rs`     | Moves   | `document`   | `environments`           |
|  [20]   | `tests/src/executor.rs`         | Moves   | `deployment` | `walk`                   |
|  [21]   | `tests/src/files.rs`            | Splits  | Parts below  | Parts below              |
|  [22]   | `tests/src/guest.rs`            | Moves   | `docker`     | `guest`                  |
|  [23]   | `tests/src/homes.rs`            | Moves   | `plan`       | `homes`                  |
|  [24]   | `tests/src/identity.rs`         | Moves   | `document`   | `identity`               |
|  [25]   | `tests/src/instances.rs`        | Moves   | `plan`       | `instances::placement`   |
|  [26]   | `tests/src/keep.rs`             | Splits  | Parts below  | Parts below              |
|  [27]   | `tests/src/launchd.rs`          | Moves   | `supervisor` | `launchd`                |
|  [28]   | `tests/src/local.rs`            | Moves   | `document`   | `local`                  |
|  [29]   | `tests/src/machine.rs`          | Moves   | `machine`    | `baseline`               |
|  [30]   | `tests/src/members.rs`          | Moves   | `document`   | `members`                |
|  [31]   | `tests/src/parts.rs`            | Splits  | Parts below  | Parts below              |
|  [32]   | `tests/src/placement.rs`        | Moves   | `plan`       | `placement`              |
|  [33]   | `tests/src/plan.rs`             | Splits  | Parts below  | Parts below              |
|  [34]   | `tests/src/probe.rs`            | Moves   | `docker`     | `probe`                  |
|  [35]   | `tests/src/proxy.rs`            | Moves   | `shares`     | `traefik`                |
|  [36]   | `tests/src/registry.rs`         | Moves   | `image`      | `registry`               |
|  [37]   | `tests/src/resolver.rs`         | Moves   | `plan`       | `resolution`             |
|  [38]   | `tests/src/resources.rs`        | Moves   | `codegen`    | `app_file`               |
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
|  [49]   | `tests/src/variables.rs`        | Splits  | Parts below  | Parts below              |
|  [50]   | `tests/src/vendors.rs`          | Moves   | `document`   | `vendors`                |
|  [51]   | `tests/src/work.rs`             | Moves   | `shares`     | `postgres::work`         |

Parts:
- `tests/src/catalog.rs`:
  - `extension_the_members_image_does_not_hold_is_refused_at_its_path` -> `document`, `members`, over a declaration input of its own
  - Every other case and helper -> `plan`, `instances::resolution`, its helpers kept apart from `placement`'s
- `tests/src/commands/emit.rs`:
  - `each_fixture_definition_prints_the_document_beside_it` -> `codegen`, `conformance`
  - `app_file_sits_where_its_project_reads_it_in_a_folder_ignoring_itself` -> `deployment`, `app_file`
  - `app_file_takes_a_new_files_mode_and_is_written_again_only_when_its_bytes_differ` -> `deployment`, `app_file`
  - `run_writing_app_files_records_its_root_and_gives_each_fixture_its_structure_from_it` -> `deployment`, `app_file`
  - `app_file_refused_or_left_out_writes_nothing`, `python_app_imports_its_resources_and_fixtures_from_inside_its_package` -> same
  - Definition and process helpers `cli`, `codegen`, and `deployment` read -> `zirbana-testing-engine`
  - Every other case -> `cli`, `emit`
- `tests/src/commands/plan.rs`:
  - `arguments_and_a_filter_the_engine_cannot_read_exit_usage_naming_them` -> `cli`, `plan`
  - `a_document_the_resolver_refuses_ends_the_command_before_it_reaches_this_computer` -> `deployment`, `plan`
  - `an_environment_other_than_local_is_refused_naming_what_it_lacks_and_changes_nothing` -> `deployment`, `bootstrap`
  - `a_daemon_whose_program_this_computer_lacks_is_refused_at_planning` -> `deployment`, `plan`
  - `ran` and `PLACED` -> `zirbana-testing-engine`, read by both suites
- `tests/src/commands/session.rs`:
  - Serve cases -> `session`, one file declared `serve::macos` (the socket stand-in) and `serve::linux::docker` (the real daemon)
  - `hold_of_a_label_whose_removal_runs_is_answered_once_it_ends` -> `session`, `serve::macos` alone
  - Attach cases other than the structure-root case -> `session`, `attach::macos` and `attach::linux::docker` the same way
  - `attach_reads_a_structure_folder_from_the_deepest_recorded_root_above_its_folder` -> `deployment`, `fixture`, under the same pair
  - Answer records, socket stand-in, and process launches -> `zirbana-testing-engine`, each suite keeping its expected answers
- `tests/src/commands/tend.rs`:
  - `a_user_sweep_with_no_home_is_refused_as_usage` -> `cli`, `housekeeping`, with no platform module
  - Every other case and helper -> `deployment`, `housekeeping::macos`
- `tests/src/commands/unlock.rs`:
  - `a_unit_the_parser_refuses_exits_usage_naming_the_refused_text` -> `cli`, `unlock`
  - State-form and missing-token cases -> `deployment`, `unlock`
  - `BUCKETED` and `unlocked` -> `zirbana-testing-engine`'s engine run, its standard input and environment kept
- `tests/src/docker.rs` (C2 renames it `body.rs`, D09 cuts it by subject):
  - `docker_of_this_computer_answers_at_the_socket_its_system_holds` -> `docker`, `endpoint`
  - `docker_older_than_the_api_the_engine_names_is_known_by_its_refusal` -> `docker`, `endpoint`
  - `loopback_port_another_container_holds_is_named_by_dockers_refused_start` -> `docker`, `endpoint`, as `allocated` moves there
  - `engines_registry_is_pulled_at_its_pin_and_publishes_on_loopback_alone_over_its_own_volume_with_bounded_logs` -> `image`, `registry`
  - `app_image_is_pulled_through_the_tunnel_at_its_manifest_and_held_under_its_stores_digest` -> `image`, `acquisition`
  - `member_built_here_is_pulled_from_each_registry_at_its_manifest_then_built_and_held_under_its_stores_digest` -> `image`, `acquisition`
  - `a_pull_a_registry_signs_with_no_credential_held_is_refused_naming_each_image_and_its_registry` -> `image`, `acquisition`
  - `a_pull_a_registry_signs_beside_a_held_value_that_does_not_decode_is_refused_naming_each_image_and_the_decode` -> same
  - `a_held_value_that_does_not_decode_leaves_a_plan_that_signs_nothing_to_run` -> `image`, `acquisition`
  - `a_signed_pull_carries_its_signer_into_the_pull_and_prints_only_its_host`, `pulled_at_three_registries` -> `image`, `acquisition`
  - Image cases build their inputs in the `image` suite, reading no `docker` suite helper
  - Every other case, constant, and fixture helper -> `docker`, `body`
- `tests/src/document.rs`:
  - Its five cases -> `document`, `decode`
  - `decode`, `checked`, `assert_refusals`, `assert_refused_at`, `directory`, `thing` -> `zirbana-testing-engine`, read by five suites
- `tests/src/files.rs`:
  - Midstream copy failure case -> `docker`, `download`: a tar entry over a reader failing midway, given to `installed`, both assertions kept
  - Every other case and helper -> `state`, `file`
- `tests/src/keep.rs`:
  - `probe_written_for_its_unit_reads_back_as_the_probe_stated` -> `document`, `keep`
  - Every other case and helper -> `plan`, `keep`, as they call the resolver's refusals
- `tests/src/parts.rs`:
  - Renderer assertions and the `proxy-fronts` snapshot -> `shares`, `traefik`
  - Case that flags and uploads reach the proxy's container -> `deployment`, `parts`, composing `fronts`, `fronted`, and `parts`
  - Topology and duplicate-port cases and every other case -> `docker`, `parts`
  - D09 rewrites `proxy.rs`'s and `parts.rs`' imports of `body`'s `Failure` and fixtures before `body` splits
- `tests/src/plan.rs`:
  - `credential_is_held_where_every_variable_of_one_of_its_sets_is` -> `plan`, `secrets`
  - `timer_is_loaded_where_unloaded_and_rewritten_where_a_file_differs` -> `supervisor`, `timer`, its reload action built in place
  - Every other case and helper -> `deployment`, `report`
- `tests/src/store.rs`:
  - Port cases and `unheld` -> `state`, `record` through C2, then `docker`, `ports` with D09
  - Every other case and helper -> `state`, `record`
- `tests/src/tend.rs`:
  - `expiring_container_past_the_deadline_in_force_goes_with_every_file_no_staying_one_holds` -> `docker`, `sweep`
  - `helper_goes_once_the_end_its_time_states_falls_before_the_previous_sweep` -> `docker`, `sweep`
  - `renewal_reads_the_traffic_of_each_expiring_container_renewed_by_activity_with_a_time` -> `docker`, `sweep`
  - `session_object_goes_once_the_socket_of_its_engine_does_not_answer` -> `docker`, `sweep`, as `swept` decides it
  - `snapshot_repository_whose_walked_folder_is_gone_is_removed_and_a_staging_one_goes_once_older_than_the_previous_sweep` -> `image`
  - Log, copy, and timer log cases with `rotated`, `sized`, `plist`, `unit` -> `supervisor`, `trim`
  - `labels`, `container`, `set` follow their readers, and the snapshot case's module is `snapshot`
- `tests/src/users.rs`:
  - `a_users_rules_grant_its_prefix_over_the_sha_256_of_its_password`, `Seen` -> `shares`, `valkey`
  - `each_user_not_current_is_set_and_each_unasked_user_is_set_off` -> `shares`, `valkey`
  - Bucket share cases, `listing`, `KEY`, `OTHER` -> `shares`, `seaweedfs`
- `tests/src/variables.rs`:
  - `local_telemetry` cases -> `deployment`, `exec`
  - Every other case and helper -> `plan`, `connection`

### [03.2]-[SNAPSHOTS_AND_FIXTURES]

| [INDEX] | [FAMILY]                            | [COUNT] | [DESTINATION]                               |
| :-----: | :---------------------------------- | ------: | :------------------------------------------ |
|  [01]   | `<case>-<app>-<language>` app files |     100 | `tests/interface/codegen/snapshots`         |
|  [02]   | `bases-*`                           |      12 | `tests/containers/image/snapshots`          |
|  [03]   | `guest-file`                        |       1 | `tests/containers/docker/snapshots`         |
|  [04]   | `launchd-*`, `systemd-*`            |      10 | `tests/hosts/supervisor/snapshots`          |
|  [05]   | `plan-*`                            |       6 | `tests/reconciliation/deployment/snapshots` |
|  [06]   | `proxy-buckets`, `proxy-fronts`     |       2 | `tests/reconciliation/shares/snapshots`     |

Fixtures:
- `tests/fixtures/definitions/<case>/` (69 files) and `tests/fixtures/tsconfig.json` stay in place
- `tests/fixtures/bases/` (3 files) -> `tests/containers/image/fixtures/bases`, with `bases.rs`
- `tests/fixtures/store/` (2 files) -> `tests/reconciliation/state/fixtures/store`, with `bucket.rs` and `files.rs`

## [04]-[LIVE_TESTS]

C2 keeps the `live-tests` package, its manifest, `live.rs`, and `support.rs` with their imports rewritten; T1 builds the support crates, crate tasks move each case, and the package goes with its last target.

### [04.1]-[FILES]

| [INDEX] | [CURRENT]                                      | [FATE]  | [SUITE]      | [MODULE]                      |
| :-----: | :--------------------------------------------- | :------ | :----------- | :---------------------------- |
|  [01]   | `Cargo.toml`                                   | Deleted | Each suite   | Rows by reading suite         |
|  [02]   | `tsconfig.json`                                | Moves   | `cli`        | `fixtures/packages`           |
|  [03]   | `tests/live.rs`                                | Deleted | Each suite   | `main.rs` and `mod` lines     |
|  [04]   | `tests/support.rs`                             | Splits  | Parts below  | Parts below                   |
|  [05]   | `tests/here.rs`                                | Splits  | Parts below  | Parts below                   |
|  [06]   | `tests/here/answered.rs`                       | Moves   | `supervisor` | `probe`                       |
|  [07]   | `tests/here/unmanaged.rs`                      | Moves   | `supervisor` | `unmanaged::macos`            |
|  [08]   | `tests/snapshot_equals_git.rs`                 | Moves   | `image`      | `snapshot`                    |
|  [09]   | `tests/engine_binary_arrives.rs`               | Splits  | Parts below  | Parts below                   |
|  [10]   | `tests/registry_read_answers_a_pull.rs`        | Splits  | Parts below  | Parts below                   |
|  [11]   | `tests/apply_brings_docker_to_local.rs`        | Splits  | Parts below  | Parts below                   |
|  [12]   | `tests/bases_build_an_app.rs`                  | Splits  | Parts below  | Parts below                   |
|  [13]   | `tests/database_share_holds_its_grants.rs`     | Moves   | `shares`     | `postgres::docker`            |
|  [14]   | `tests/docker_answers_at_the_named_version.rs` | Moves   | `docker`     | `endpoint::docker`            |
|  [15]   | `tests/docker_installs_on_linux.rs`            | Splits  | Parts below  | Parts below                   |
|  [16]   | `tests/fixture_gives_each_test_a_database.rs`  | Moves   | `session`    | `fixtures::docker`            |
|  [17]   | `tests/guest_starts_under_its_home.rs`         | Splits  | Parts below  | Parts below                   |
|  [18]   | `tests/image_builds_over_grpc.rs`              | Splits  | Parts below  | Parts below                   |
|  [19]   | `tests/launchd_keeps_a_job.rs`                 | Moves   | `supervisor` | `launchd::macos`              |
|  [20]   | `tests/lima_alone_runs_docker.rs`              | Splits  | Parts below  | Parts below                   |
|  [21]   | `tests/member_image_reaches_one_digest.rs`     | Splits  | Parts below  | Parts below                   |
|  [22]   | `tests/parts_start_under_up.rs`                | Moves   | `deployment` | `parts::docker`               |
|  [23]   | `tests/plan_reads_the_secret_store.rs`         | Moves   | `deployment` | `plan::account`               |
|  [24]   | `tests/plan_sees_a_hand_change.rs`             | Moves   | `docker`     | `observation::docker`         |
|  [25]   | `tests/postgres_image_holds_its_extensions.rs` | Moves   | `image`      | `member::docker`              |
|  [26]   | `tests/postgres_store_keeps_its_work.rs`       | Splits  | Parts below  | Parts below                   |
|  [27]   | `tests/queue_share_sends_once.rs`              | Moves   | `shares`     | `postgres::work::docker`      |
|  [28]   | `tests/ready_holds_until_the_probe_passes.rs`  | Moves   | `docker`     | `probe::docker`               |
|  [29]   | `tests/registry_reaches_a_machine.rs`          | Moves   | `image`      | `registry::remote`            |
|  [30]   | `tests/session_outlives_its_caller.rs`         | Splits  | Parts below  | Parts below                   |
|  [31]   | `tests/shares_of_valkey_and_seaweedfs.rs`      | Splits  | Parts below  | Parts below                   |
|  [32]   | `tests/signed_pull_reaches_the_daemon.rs`      | Moves   | `image`      | `registry::account`           |
|  [33]   | `tests/ssh_holds_a_bare_machine.rs`            | Splits  | Parts below  | Parts below                   |
|  [34]   | `tests/ssh_reaches_docker_on_a_machine.rs`     | Splits  | Parts below  | Parts below                   |
|  [35]   | `tests/store_locks_a_unit.rs`                  | Splits  | Parts below  | Parts below                   |
|  [36]   | `tests/supervisor_carries_out_a_plan.rs`       | Moves   | `supervisor` | `launchd::macos`              |
|  [37]   | `tests/systemd_keeps_a_unit.rs`                | Splits  | Parts below  | Parts below                   |
|  [38]   | `tests/tend_sweeps_this_computer.rs`           | Moves   | `deployment` | `housekeeping::macos::docker` |
|  [39]   | `tests/traffic_renews_a_deadline.rs`           | Moves   | `docker`     | `deadline::docker`            |
|  [40]   | `tests/up_serves_an_app.rs`                    | Moves   | `deployment` | `up::docker`                  |
|  [41]   | `tests/baseline_converges.rs`                  | Splits  | Parts below  | Parts below                   |

Parts, paths under `live-tests/tests/`:
- `support.rs`:
  - `succeeded`, `awaited` -> `zirbana-testing`, one checked run and one bounded wait
  - `socket`, `local_docker`, `built`, `SYSTEM`, `home`, `daemons`, `daemon` -> `zirbana-testing-engine`, its one Docker reach
  - `musl` -> `zirbana-testing-engine`, over explicit targets and a profile, each target's zig rows and artifact returned
  - `inner` -> `docker`, and `settled` -> `supervisor`, each its one reading suite
- `live.rs`: its `#![feature]` line joins each engine suite's `main.rs`, and its `#[cfg]` lines move to `mod lima` and `mod macos` lines
- `here.rs`:
  - `every_request_names_the_version_and_the_host_over_a_connection_of_its_own` -> `docker`, `endpoint`
  - `an_upgraded_call_carries_its_stream_through_the_transport`, `answered` -> `docker`, `endpoint`
  - `a_socket_with_no_daemon_names_the_command_that_starts_docker` -> `docker`, `access`
  - Guest cases, `stood_in`, `PATH` -> `docker`, `guest`
- `engine_binary_arrives.rs`:
  - `through_each_package_manager_with_no_install_script_under_each_registry_size_limit_on_this_mac` -> `cli`, `packages::macos`
  - `through_each_package_manager_with_no_install_script_under_each_registry_size_limit_on_linux`, `Made` -> `packages::macos::docker`
  - Its shared types and helpers, `packed` among them -> `cli`, `packages::macos`, its Darwin and musl builds through `musl`
  - Maturin's build stays apart from `musl`, and `packages::macos`' `mod` line takes `#[cfg(target_os = "macos")]`
  - Its material paths read `fixtures/packages` and the workspace root from the suite's manifest
- `registry_read_answers_a_pull.rs`:
  - `a_repository_no_anonymous_read_reaches_is_one_its_host_signs` -> `image`, `registry`
  - `a_credential_its_registry_refuses_fails_the_read_as_the_registry_s_own_answer` -> `image`, `registry`
  - `a_reference_its_registry_does_not_answer_fails_naming_it` -> `image`, `registry`
  - `a_public_image_is_read_anonymously_at_the_digest_docker_reads` -> `image`, `registry::docker`
  - `a_private_repository_is_read_signed_by_its_host`, `configured` -> `image`, `registry::account`
  - `a_public_image_stays_anonymous_where_its_host_s_credential_is_held` -> `image`, `registry::account`
- `apply_brings_docker_to_local.rs`:
  - `pull_that_finds_another_digest_than_the_plans_fails_naming_its_image_and_that_digest` -> `image`, `acquisition::docker`
  - `BASE` -> `zirbana-testing-engine`, the pinned input both suites read
  - Every other case and helper -> `deployment`, `apply::docker`
- `bases_build_an_app.rs`:
  - Its six cases with their Docker fixture helpers -> `image`, `bases::docker`, the tree read at `fixtures/bases`
  - `tests/src/bases.rs`' own helpers stay in `bases`, apart from these, and `solve` imports from `bases::docker`
  - `ran` -> `zirbana-testing`, its process failure in that crate's error
  - `Trial` -> the image suite's error enum, one `#[from]` of `ImageError` and one of `DockerError`, evaluation and snapshot context kept
- `docker_installs_on_linux.rs`:
  - `docker_installs_on_a_fresh_linux_guest`, `GUEST` -> `docker`, `access::lima`
  - `docker_answers_inside_a_guest` -> `docker`, `access::inside`, its `#[ignore]` gone
  - `escaped` -> `docker`, `access`, read by both
  - Outer case builds `zirbana-docker-tests` target `docker` and selects `access::inside::docker_answers_inside_a_guest`
  - `Guest` -> the one Lima stand-in of `zirbana-testing-engine`
- `guest_starts_under_its_home.rs`:
  - `a_program_is_fetched_again_where_its_receipt_names_another_pin_or_it_is_gone` -> `docker`, `guest::macos`
  - `the_guest_is_made_restarted_and_started_under_its_home`, `PATH` -> `docker`, `guest::lima`
  - `Home` -> the one Lima stand-in
- `image_builds_over_grpc.rs`:
  - Local build cases, `committed`, `filed`, `BUSYBOX` -> `image`, `solve::docker`
  - `an_app_builds_on_a_machine_s_docker_from_this_computer_s_snapshot_through_a_forward_of_its_port` -> `image`, `solve::remote`
  - `removed` -> `image`, `solve`, read by both need modules
- `lima_alone_runs_docker.rs`: its cases and helpers -> `docker`, `guest::lima`, `Home` -> the one Lima stand-in
- `member_image_reaches_one_digest.rs`:
  - Its digest assertions -> `image`, `member::docker`
  - Its `Gateway::Lima` assertion -> `image`, `member::macos::docker`, as Linux's daemon answers a bridge
  - D11 moves `member-image.yml`'s selector to the `default` profile, `zirbana-image-tests`, target `image`, and `member::docker`
- `postgres_store_keeps_its_work.rs`:
  - C2 rewrites its `#[path]` to `../../crates/background-work/worker/tests/cases.rs`
  - With W1 its cases and helpers -> `worker`, `postgres::docker`, `mod postgres` under `#[cfg(feature = "postgres")]`
  - With W1 `on` and the per-case server go for SQLx's per-case databases on the setup script's server
  - Each case then owns its database, template, role, and application names, and the TLS case runs on a server of its own
- `session_outlives_its_caller.rs`:
  - `session_removes_a_killed_callers_objects_and_then_exits` -> `session`, `reaping::docker`
  - `tend_removes_what_a_killed_session_process_left` -> `deployment`, `housekeeping::docker`
  - `Answer`, `attached`, `made`, `cleared`, `held` -> `zirbana-testing-engine`, read by both, failing with its own error
- `shares_of_valkey_and_seaweedfs.rs`:
  - Cache and kept data cases, `login`, `code`, `logged`, `users` -> `shares`, `valkey::docker`
  - `bucket_shares_reach_their_own_bucket_alone_are_retired_and_enabled_again` -> `shares`, `seaweedfs::docker`
  - `Case`, `cleared`, `port_of`, `kept` -> `shares`, and `socket` -> the Docker reach of `zirbana-testing-engine`
- `ssh_holds_a_bare_machine.rs`: its case, `Base`, `GUEST` -> `ssh`, `connection::lima`, `Home` -> the one Lima stand-in
- `ssh_reaches_docker_on_a_machine.rs`:
  - Its cases and `written_out` -> `ssh`, `connection::remote`
  - `variable` -> `zirbana-testing`, the variable a `remote` case reads, failing the case when missing
  - `ssh`, `host_key`, `drawn`, `machine` -> the remote fixture of `zirbana-testing-engine`, read by `ssh` and `image` remote cases
- `store_locks_a_unit.rs`:
  - `a_named_plan_checks_its_store_on_r2_and_refuses_one_the_token_does_not_reach` -> `deployment`, `bootstrap::account`
  - `unlock_removes_a_crashed_run_s_lock_on_r2_and_prints_its_holder_then_finds_none` -> `deployment`, `unlock::account`
  - Its lock and B2 cases -> `state`, `bucket::account`, opening stores through `state`'s `reached`
  - Its bucket setup and cleanup -> `zirbana-testing-engine` over its own storage client, naming no `state` type
  - `Holder` and `listed` stay in the `state` cases, and `variable` -> `zirbana-testing`
- `systemd_keeps_a_unit.rs`:
  - `the_driver_carries_out_each_change_of_a_user_and_a_system_unit` and its helpers -> `supervisor`, `systemd::docker`
  - `inside_*` cases and helpers -> `supervisor`, `systemd::inside`, the prefix dropped and `tend` read `housekeeping`
  - `HOME` and `text` -> `supervisor`, `systemd`, read by both need modules
  - Outer case builds `zirbana-supervisor-tests` target `supervisor`, selects `systemd::inside::`, and reads `fixtures/systemd`
  - Its expected test names follow the new paths, and `--include-ignored` goes with the `#[ignore]` lines
- `baseline_converges.rs`: its case and helpers -> `deployment`, `baseline::lima`, as it checks baseline, timer, and housekeeping together
- `baseline_converges.rs`: `Stand` -> the one Lima stand-in
- `database_share_holds_its_grants.rs`: its child run names the qualified case path and asserts the child case ran
- `plan_sees_a_hand_change.rs`: C2 keeps its `Unchanged` expectation, and D09 makes it a drift over the last applied values
- Per-file error enums join their suite's one error enum, which holds its crate's error and that of `zirbana-testing`
- Copies of the Docker reach in `member_image_reaches_one_digest.rs`, `parts_start_under_up.rs`, `queue_share_sends_once.rs` -> its one reach
- Copies in `postgres_image_holds_its_extensions.rs` and `shares_of_valkey_and_seaweedfs.rs` -> its one reach, host or guest kept
- Nextest groups and exclusive rows of the sweep and member image cases move with their modules and stay until each case isolates

### [04.2]-[MATERIAL]

| [INDEX] | [TREE]                   | [FILES] | [DESTINATION]                             |
| :-----: | :----------------------- | ------: | :---------------------------------------- |
|  [01]   | `bases_build_an_app/`    |      35 | `tests/containers/image/fixtures/bases`   |
|  [02]   | `engine_binary_arrives/` |       8 | `tests/interface/cli/fixtures/packages`   |
|  [03]   | `systemd_keeps_a_unit/`  |       2 | `tests/hosts/supervisor/fixtures/systemd` |

- `pyproject.toml`'s exclusion of the uv package template moves to `tests/interface/cli/fixtures/packages/uv/pyproject.toml`
- `fixture_gives_each_test_a_database.rs` reaches `packages/javascript/zirbana` from the workspace root its suite manifest names

## [05]-[CHECKS]

Counts over the 498 files of `crates/`, `tests/`, `live-tests/`, and `xtask/`:

| [INDEX] | [AREA]        | [MOVES] | [STAYS] | [SPLITS] | [DELETED] |
| :-----: | :------------ | ------: | ------: | -------: | --------: |
|  [01]   | `crates/`     |      95 |       0 |       43 |        12 |
|  [02]   | `tests/`      |     168 |      70 |       16 |         3 |
|  [03]   | `live-tests/` |      65 |       0 |       19 |         2 |
|  [04]   | `xtask/`      |       5 |       0 |        0 |         0 |
|  [05]   | Total         |     333 |      70 |       78 |        17 |

Graph checks:
- Cycles: [01]'s rows run in topological order, each crate reading rows above it alone
- Purity: `document` takes `types`, `catalog` member and base code, and vendor options, whose rows name no I/O crate
- Purity: `plan` takes `resolver`, `folder.rs` (`hmac-sha256`, `hex`), `connection.rs` (`url`, `secrecy`), and `StateUnit`
- Purity: `codegen` reads `document` alone and holds no file, process, or clock call
- One concept: each Docker, supervisor, share, machine, and registry module of [02] sits in one crate
- Renames: `containers` category, `ResourceKind` and `StateUnit` in `plan`, `housekeeping` for `tend`, `clients/<vendor>`
- Renames: `zirbana-testing` and `zirbana-testing-engine`, and `tests/src/docker.rs` as `body`

## [06]-[DECISIONS]

Places the settled documents leave open or contradict, each with its evidence and answer:
- `types/src/host.rs`: path-dispositions C2 sends it to `supervisor`, foundations [09] review point [06] to `document`
  - Answer: `document`, as `ssh` reads `Scope` and `docker` reads `Os`
- `drivers/src/docker/context.rs`: path-dispositions C2 sends it to `docker`, and its one item `evaluated` reads `Evaluation` and `reading`
  - Answer: `image`, holder of closure readings by ARCHITECTURE [02.3]
- `planner/src/plan.rs`: foundations [04.5] sends it to `plan`, and `Local` names `docker::Steps`, `Guest`, `supervisor::Change`
  - Answer: `deployment/report.rs`, `unheld` alone to `plan`, until D05 prints the one operation graph
- `planner/src/folder.rs` reads `docker::guest::NAME` (`folder.rs:6`), a `plan` to `docker` cycle: the guest's name moves to `plan`
- `planner/src/docker.rs`'s `Wanted` holds `Image` (`docker.rs:85`), whose routes build members through `image`
  - Answer: `docker` takes an `ImageSelector`, `image` owns acquisition, `deployment` runs acquisitions before the containers
  - Registry sits whole in `image/registry.rs`, its body built through `docker`'s `created`, and the probe's image acquired with it
- `planner/src/proxy.rs`: `docker::parts` calls `fronted` (`docker.rs:349`), and `docker` reads no `shares`
  - Answer: `Front` in `plan`, `fronts` in `docker` validating aliases and ports, `fronted` in `shares`, `parts` taking its output
  - `shares` precedes `docker` in [07], so residual `cli` composes `fronts`, `fronted`, and `parts` until `deployment` does
- `drivers/src/share.rs` dispatches over `Docker` and `state`'s record: `planned` and `carried` move to `deployment`
  - `shares` takes a validated input and reads `document`, `plan`, and `worker` alone, and pooler and router files stay `docker` files
- `store/src/bucket.rs`'s `r2` calls Cloudflare: its calls and their errors go to `vendors/cloudflare.rs`, its composition to `deployment`
  - No residual `store` stays: residual `cli` holds the composition from step 8 to step 12
- `store/src/exchange.rs` and `written`: path-dispositions C2 deletes them, and `docker`, `image`, `machine`, `shares`, `vendors`, `state` read them
  - No crate all six may read holds HTTP: `reqwest` reaches `shares` at step 6, `vendors` at step 7, and every other site at step 8
  - Step 8 also stages each write at its owner, residual `drivers` sites included
  - `reqwest` joins `Cargo.toml` and `deny.toml` in C2, owner of ledger row [40], and `hyper-rustls` leaves once its live readers move
- Each `reqwest` client keeps the call it replaces: HTTPS alone but SeaweedFS's local HTTP, the answer and each body read bounded
  - Redirects stay off but at `fetched`, status and body reach each failure, and a request built wrong stays apart from one sent and lost
- `fetch.rs` `exchanged`: foundations [09] point [09] keeps `hyper` at `image` for `registry.rs:77`, a loopback `TcpStream` `reqwest` reaches
  - Answer: `exchanged` at `supervisor/probe.rs` alone, an SSH channel stream, and `image`'s `got` and `read` on `reqwest`
- `catalog`'s `Member` and `Machine` collide in `document` with `slots`' `Member` and `environment`'s `Machine`
  - Answer: `MemberOverride` keeps the declaration's one-variant domain, and `Machine<U>` goes for `NEVec<U>`
- `Home` of `folder.rs` and of `resolver/src/shares.rs`, and `Instance` of `environment.rs` and the fixture protocol, collide in exports
  - Answer: `EngineHome` for the folder layout and `FixtureInstance` for the fixture's shared or own server, each spelled as before on the wire
- `catalog::folder` collides with `app.rs`'s `folder`: it becomes `Base::folder`
- `catalog::tagged` reads any text: it stays private to `document`, and `image` reads tags through `oci-spec` and each version crate
- `StateUnit`: ARCHITECTURE [02.2] puts it in `Address` of `plan`, so `store`'s `Unit` moves to `plan/address.rs`
- `Label`, `FIXTURE`, `OWN`, `path`, `SYSTEM`: read below `session` and `supervisor`
  - Answer: `Label` and `FIXTURE` to `document/session.rs`, `OWN` to `plan/folder.rs`, `Os::default_path` and `SYSTEM` to `document/host.rs`
- `MINUTES` is the housekeeping period, so `plan/keep.rs` holds it as `HOUSEKEEPING_MINUTES`
- `held` and `codec` of `session.rs`: `up` holds a label through them, so `deployment` owns them and `session` reads them
- `session.rs` removes a run label's objects through `docker` (`session.rs:34-39`), and ARCHITECTURE gives run-label reaping to `session`
  - Answer: `session` reads `docker`, an acyclic edge joined to ARCHITECTURE [07.3]
  - Handle in `deployment` wrapping `local` and `removed` would forward calls unchanged, which CLAUDE.md refuses
- `cli/src/commands/probe.rs` calls `supervisor`'s `answered` alone: `cli` calls it, an acyclic edge joined to ARCHITECTURE [07.3]
  - Function in `deployment` calling `answered` alone would forward a call unchanged, which CLAUDE.md refuses
- `russh` stays in `ssh`: `exec_stdio` and `direct` hand streams and `SshError`, so `docker` and `supervisor` name no `russh` type
- Roots record where app files sit: `app_file.rs` writes them and `fixture.rs` reads them, so their trim joins `deployment`, not `image`
- `ConfigError` joins `CodegenError` with its `DataErr` exit kept per variant, the one enum holding both exit categories
- Command logic calls `emitted` (`apply.rs:70`, `plan.rs:131`): `emit` stays in `cli`, which hands `deployment` the decoded `Document`
- `StoreError::Bucket` and `EngineError::Bucket` differ in payload and exit: `BucketEndpoint` and `BucketPrerequisite` keep both
- `ClosureError` joins `ImageError`, so a test enum holding both takes one `#[from]` of `ImageError`
- ARCHITECTURE [07.3] drew no edge for reads the code holds: `cli` and `deployment` reading `document`, `cli` and `session` reading `plan`
  - Answer: each edge joined ARCHITECTURE [07.3], pure crates below, so no cycle forms
- `zirbana-testing-engine` reads `document`, `plan`, `ssh`, and `docker` for its decode helpers, Docker reach, and remote fixture
  - Answer: the edge joined ARCHITECTURE [07.3], and its bucket fixture names no `state` type
- ARCHITECTURE [05.1] gave registry hosts to `image`, its tree to `document`: hosts and `HUB_KEY` sit in `document`, credentials in `image`
- Credential variable names (`DOCKER_AUTH_CONFIG`, `TOKEN` rows) are arguments of `cli`, so they sit in `document`
- `ported`: foundations [04.5] sends it to `docker`, PLAN's D07 line hands port draws to D09, so C2 keeps it in `state`
  - D09 moves the allocator over projected assignments and returns reassignments, `deployment` writing them to `state`
- `xtask/tests/generated.rs`: path-dispositions X2 names a `tests/fixtures/resources/portfolio` constant the file lacks
  - Answer: it stays in place, as ARCHITECTURE [07.4] states
- `tend` timer label `zirbana.tend.<digest>` names installed jobs: C2 keeps it, and D14 removes the old timer before loading the new one
- `app_file`: ARCHITECTURE [05.1] names app file writers, so Python's `resources` module, `cli`'s, and the suites take `app_file`
  - TypeScript's `resources.rs` keeps its name, as it also writes the declaring package's resource records
- `tests/src/docker.rs` keeps the name `body`, as PLAN's C2 line states, and D09 cuts its cases by subject
- Registry and signed pull cases sit under `registry::remote` and `registry::account` with no `docker` below, as ARCHITECTURE [07.4] states
- Foundations [05.8] rows the code contradicts:
  - [13], [46], [83]: housekeeping cases go to `deployment` `housekeeping`, and `tests/src/tend.rs` splits by owner
  - [25], [42]: `keep.rs` and `spellings.rs` call the resolver, so `plan`
  - [32]: `tests/src/plan.rs` follows `report.rs` to `deployment`, and [43]'s port cases go to `docker` `ports` with D09
  - [48]: `variables.rs` cases take `connection`, the word ARCHITECTURE [02.1] gives connection values
  - [50]: `work.rs` calls `planner::share`, so `shares` `postgres::work`
  - [57]: `here.rs`'s socket case calls `access::accessed`, so `access`
  - [58]: `here/answered.rs` calls `supervisor::answered`, so `supervisor` `probe`
  - [61]: `engine_binary_arrives` builds `aarch64-apple-darwin` in both cases, so `packages::macos`
  - [63]: Digest case runs an acquisition, so `image` `acquisition::docker`
  - [76]: Its `tend` case goes to `deployment` `housekeeping::docker`
  - [84]: `baseline_converges` checks baseline, timer, and housekeeping, so `deployment` `baseline::lima`
  - [86]: Fetch case starts no guest, so `guest::macos`
  - [92], [93]: R2 plan and unlock cases go to `deployment`, the Doppler plan case to `deployment` `plan::account`, neither needing Docker
  - [21], [53], [73], [95] to [98]: counts and names the tree no longer holds

## [07]-[ORDER]

C2 runs 15 steps, and each is a checkpoint: `cargo check --workspace --all-targets` passes before the next step starts, and a red check stops the move. A step builds its crates from every part [02] sends them, rewrites each reader left in old crates, `tests`, and `live-tests`, and deletes each old crate it empties. At every step the root `Cargo.toml` lists old and new roots as explicit `members` and `default-members`, its `[workspace.dependencies]` path rows follow, and `.cargo/deny.toml` wrappers, `clippy.toml` reasons, and `.config/mise.toml` tasks name the packages that step leaves:
1. `worker` to `background-work/worker`, its test target kept and the `live-tests` `#[path]` rewritten
2. `document` from `types` but its credentials, `document`, `catalog`'s member and base option code, vendor options, the wire records, and [06]'s values
3. `codegen`, reading `document` alone, `IGNORE_FILE` and `IGNORE_TEXT` moved into residual `cli`
4. `plan` from `resolver`, `folder.rs`, `connection.rs`, `unheld`, `OWN`, `HOUSEKEEPING_MINUTES`, `StateUnit`, `Front`, deleting `resolver`
5. `ssh` from `drivers/src/ssh.rs` but `dial_stdio`, and the `SshError` variants
6. `shares` from `planner/src/share.rs`, `proxy.rs`, and `drivers/src/share/*`, their dispatch left in residual `drivers`
7. `vendors` from `secrets.rs`, Cloudflare's `API`, `REGION`, `endpoint`, and `r2`'s calls, deleting `providers`
8. `state` from `store`, `exchange.rs` and `written` replaced at every reader, `r2`'s composition into residual `cli`, deleting `store`
9. `docker` and `image` together, `Change::Pull` replaced by acquisitions the executor runs first, deleting the `types` and `catalog` residuals
10. `machine` from both `machine.rs` files, Docker's remote install already in `docker/access.rs`
11. `supervisor` from both `supervisor` trees, trims, the timer, and `exchanged`
12. `deployment` from `executor`, `report.rs`, residual `cli`'s command logic and composition, and the share dispatch, deleting `executor` and `drivers`
13. `session` from `serve`, `attach`, and the labels, deleting `planner`
14. `cli` to `interface/cli`, `probe` calling `supervisor`, and `pyproject.toml`'s `manifest-path` on its manifest
15. `xtask` without `src/`, with its `[[bin]]`

Steps 2 and 9 also carry their workflow and tool edits: step 2 widens `bump.rs`'s walk, reads `zirbana_document::read` in `xtask`, and moves `member-image.yml`'s paths, trigger, checkout, context, and Dockerfile; step 9 rewrites the `Change::Pull` cases of `tests` and `live-tests`.
