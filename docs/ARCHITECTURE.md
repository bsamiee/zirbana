# [ARCHITECTURE]

Projects describe resources by app key. Environments map those keys to services and machines. The Rust engine owns that mapping and the history of effects. Capability libraries also operate independently of a project.

## [01]-[ENTRY_POINTS]

Cargo treats the [root manifest](../Cargo.toml) as a virtual workspace. Each library declares a `[lib]` target at `lib.rs`. Target roots declare modules, features and public exports. Related operations can share one target. For a subject with child modules, keep the parent file beside its directory as in `crates/containers/build/buildkit.rs` and `buildkit/`. [Cargo targets](https://doc.rust-lang.org/cargo/reference/cargo-targets.html)

- [cli/main.rs](../cli/main.rs) starts the terminal runtime. [Commands](../cli/commands.rs) dispatch requests and deliver exit status
- [MCP](../crates/infrastructure/mcp/) shares [requests](../crates/infrastructure/deployment/requests.rs) with the CLI
- [xtask/main.rs](../xtask/main.rs) runs repository tasks. It has no role in the installed engine
- [Language packages](../sdks/) provide definition builders, app helpers and access to the installed engine

## [02]-[FROM_DEFINITION_TO_EFFECT]

For a request such as `api.db`, the declaration identifies a database. An instance selects the server. Databases on one server retain separate data, roles and connection limits.

[deployment/definition](../crates/infrastructure/deployment/definition.rs) evaluates the language entry point. [definition/project](../crates/definition/project/) decodes the versioned document and relates errors to the declaration.

[deployment/configuration](../crates/infrastructure/deployment/configuration.rs) locates each generated app file and prepares declared queries in a disposable database. [postgres/statements](../crates/databases/postgres/statements.rs) describes SQL through the database protocol. [definition/configuration](../crates/definition/configuration/) renders the same interface for a checkout and a captured build.

[placement/resources](../crates/infrastructure/placement/resources.rs) resolves local services. [placement/placement](../crates/infrastructure/placement/placement.rs) resolves a named environment. [services](../crates/infrastructure/placement/services.rs) assigns requests to instances. [scheduling](../crates/infrastructure/placement/scheduling.rs) accounts for capacity, constraints, quotas and price evidence. [dependencies](../crates/infrastructure/placement/dependencies.rs) links apps to what they use, and [selection](../crates/infrastructure/placement/selection.rs) states what a change to chosen addresses includes, requires and affects.

[deployment/plan](../crates/infrastructure/deployment/plan.rs) combines placement with native observations and stored ownership. The report distinguishes proposed effects from missing evidence. An offer can exist without an implementation that can provision it.

[deployment/rollout](../crates/infrastructure/deployment/rollout.rs) coordinates application of the definition. [remote](../crates/infrastructure/deployment/remote.rs) handles named machines. [services](../crates/infrastructure/deployment/services.rs) reconciles self-hosted instances. [hosted](../crates/infrastructure/deployment/hosted.rs) coordinates managed database operations.

[deployment/record](../crates/infrastructure/deployment/record.rs) records what a deployment owns, and [journal](../crates/infrastructure/deployment/journal.rs) the operations it requested. [rollback](../crates/infrastructure/deployment/rollback.rs) restores a release. [retirement](../crates/infrastructure/deployment/retirement.rs) plans removal from ownership and current observations. [continuity](../crates/infrastructure/deployment/continuity.rs) manages database archives separately.

Direct `apply` plans from current inputs. A [saved deployment](../crates/infrastructure/deployment/plan/saved.rs) binds a named environment to the reviewed definition, engine, state, schema files, image digests, placement and live resource identities. The executor observes the targets again and claims the observed state before acting. The journal distinguishes an interrupted execution from an unrelated change. [Releases](design/releases.md) describes the current limits.

## [03]-[INTERRUPTION_AND_OWNERSHIP]

[State](../crates/infrastructure/state/) claims addresses and keeps one value per address over any store with conditional writes. Holders of unrelated addresses write at the same time. It does not interpret values, so requests and their receipts belong to its callers. Deployment claims the whole environment and stores its own operation journal in those values. A saved plan compares its basis to the snapshot it was prepared against. The basis cannot establish that a supplier's live resource is unchanged.

[Provisioning](../crates/infrastructure/deployment/provisioning.rs) records a request before dispatch. Its private `Resource` trait identifies an observed object. The caller supplies the read, completion predicate, submission and status operations. Machines, disks, snapshots, images, addresses and managed servers take those operations from the `Supplier` contract of [accounts](../crates/cloud/accounts/README.md). Each provider states whether a request can be sent again and which mark or name recovers a lost reply.

- Read the native ID in the recorded account, project and region. A matching display name alone cannot establish ownership
- Resume from a receipt or recover by request ID. Leave creation pending while a second purchase is possible
- Recheck the claim before another mutation. A claim cannot cancel a request already accepted by a supplier
- Keep ownership and partial outcomes through failure. A replacement must distinguish the predecessor from the successor before retiring either
- Register a checkout for SQL fixtures after publishing app files. Hold its lock during registration and cleanup

## [04]-[LIBRARIES]

Paths below start at [crates](../crates/). Each category groups packages. The public package name is `zirbana-<package>` except for `definition/project`, published as `zirbana`.

| [INDEX] | [CATEGORY]       | [PACKAGES]                                 | [RESPONSIBILITY]                       |
| :-----: | :--------------- | :----------------------------------------- | :------------------------------------- |
|  [01]   | `definition`     | `project`, `bindings`                      | Model and builders                     |
|  [02]   | `definition`     | `configuration`, `resources`               | App access and connection types        |
|  [03]   | `infrastructure` | `deployment`, `placement`, `state`, `mcp`  | Resolution, execution and records      |
|  [04]   | `infrastructure` | `provisioning`                             | Graph of changes and their records     |
|  [05]   | `cloud`          | `accounts`, `compute`, `costs`             | Clients, offers, machines and charges  |
|  [06]   | `containers`     | `build`, `registry`, `docker`              | BuildKit, OCI and Docker Engine        |
|  [07]   | `databases`      | `postgres`, `valkey`, `managed-databases`  | Data services and hosted servers       |
|  [08]   | `storage`        | `object-storage`, `backup`                 | Buckets, archives and retention        |
|  [09]   | `networking`     | `virtual-networks`, `mesh-networks`        | Cloud networks and peers               |
|  [10]   | `networking`     | `dns`, `reverse-proxy`, `edge`             | Names, routes, tunnels and caching     |
|  [11]   | `hosts`          | `terminal`, `ssh`, `machine`, `filesystem` | Processes, host operations and files   |
|  [12]   | `hosts`          | `service-manager`, `leases`, `lima`        | Supervision, holders and local VMs     |
|  [13]   | `messaging`      | `jobs`                                     | Queues, workflows and streams          |
|  [14]   | `observability`  | `telemetry`, `monitoring`                  | Signals, probes, objectives and alerts |
|  [15]   | `security`       | `secret-stores`                            | Doppler secret retrieval               |

Application-facing libraries consume plain inputs. The packages that interpret the project model are bindings, configuration, placement, deployment and MCP. Shared provider clients belong in accounts. Each capability owns its provider-specific protocol, native IDs and supported operations. The definition can expose provider choices explicitly without selecting an unrelated service.

## [05]-[PLANNED_EXECUTION]

Extend the saved deployment format to describe each operation by address, action, dependencies, typed inputs, live prerequisites, data effects, cost and artifact identities. Inputs produced by earlier operations refer to the producer and its output. Values needed only during execution are resolved then. A stale prerequisite stops the affected work and its dependents.

Keep scheduling and recovery in deployment until the common protocol works across a provider request and a host change. Extract the reusable operation model into `infrastructure/provisioning` when it can run with ordinary inputs. An address claim must cover every affected shared object, including a shared database server. Different apps can proceed independently only when their claims and dependencies permit it.

Controller responsibilities include schedules, drift, renewal and event delivery. A machine agent observes local workloads and applies host operations. A client can drive a one-off change without either role. A plan that requires continuing work must identify where the work runs after the client exits. [Roadmap](ROADMAP.md) specifies the remaining implementation and [releases](design/releases.md) defines the recovery contract.
