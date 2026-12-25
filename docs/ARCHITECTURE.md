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

[deployment/plan](../crates/infrastructure/deployment/plan.rs) combines placement with native observations and stored ownership, and builds the graph of [changes](../crates/infrastructure/deployment/changes.rs) that `apply` runs, for [named environments](../crates/infrastructure/deployment/apply/graph.rs) and for [this computer](../crates/infrastructure/deployment/development/graph.rs). A change is what differs between the declaration, the record of its address and the live object. The report distinguishes these changes from missing evidence. An offer can exist without an implementation that can provision it.

[deployment/rollout](../crates/infrastructure/deployment/rollout.rs) coordinates application of the definition. [apply](../crates/infrastructure/deployment/apply.rs) runs that graph for a named environment or the apps a team names. [development](../crates/infrastructure/deployment/development.rs) runs it on this computer, for `apply`, `up` and `exec`. [services](../crates/infrastructure/deployment/services.rs) reconciles self-hosted instances. [hosted](../crates/infrastructure/deployment/hosted.rs) coordinates managed database operations.

[deployment/record](../crates/infrastructure/deployment/record.rs) records what a deployment owns. [release](../crates/infrastructure/deployment/release.rs) records what each app runs. [rollback](../crates/infrastructure/deployment/rollback.rs) applies recorded releases again. [retirement](../crates/infrastructure/deployment/retirement.rs) plans removal from ownership and current observations, and runs it as a graph in the order of recorded dependencies. [continuity](../crates/infrastructure/deployment/continuity.rs) manages database archives separately.

Direct `apply` plans from current inputs. A [saved plan](../crates/infrastructure/deployment/plan/saved.rs) holds the graph with the definition, engine and state it was decided on. The executor builds the graph again from live observations. It continues when each address still needs the reviewed change or already received it from this plan, and otherwise names the address that changed. [Releases](design/releases.md) describes the current limits.

## [03]-[INTERRUPTION_AND_OWNERSHIP]

[State](../crates/infrastructure/state/) claims addresses and keeps one value per address over any store with conditional writes. Holders of unrelated addresses write at the same time. It does not interpret values, so requests and their receipts belong to its callers. `apply` claims the addresses its graph writes and reads, so runs for unrelated apps proceed at the same time. A run for the whole environment claims all of it. Each request is a value of its own, and each release names the apps it covers. A saved plan compares its basis to the snapshot it was prepared against. The basis cannot establish that a supplier's live resource is unchanged.

[Provisioning](../crates/infrastructure/provisioning/) runs changes as one dependency graph. It passes typed outputs between them, bounds the work at each supplier account and host, records each request at its address and resumes it after an interruption. A failure withholds its dependents alone. Machines, disks, networks, zones, tunnels, buckets and managed servers supply their operations through the `Supplier` contract of [accounts](../crates/cloud/accounts/README.md). Each provider states whether a request can be sent again and which mark or name recovers a lost reply.

Named apply runs on that graph. Every order to a supplier is recorded at the address of its object, and apply, removal, `state adopt` and `state repair` perform it through the same [dispatch](../crates/infrastructure/deployment/suppliers.rs). The release of an app, its tasks and seeds, public host names, previews and backups are records of the same kind. Rollback is a named apply of recorded releases.

`up`, `exec` and local apply use the same [change builder](../crates/infrastructure/deployment/changes.rs), service, database, task and process steps, and executor as named apply. This computer is `machine:local`. One claimed store per checkout holds its folder, Docker daemon, ports, credentials and records. The claim ends with its process. A second session of a checkout waits for the first to finish starting and then shares what runs.

- Record an object the definition only reads without an owner. No path changes or removes it
- List what an account holds in the plan before a first adoption there, and refuse an object with another owner
- Keep a protected object and the data of an app that is gone until the team releases or names it
- Read the native ID in the recorded account, project and region. A matching display name alone cannot establish ownership
- Resume from a receipt or recover by request ID. Leave creation pending while a second purchase is possible
- Recheck the claim before another mutation. A claim cannot cancel a request already accepted by a supplier
- Keep ownership and partial outcomes through failure. A replacement must distinguish the predecessor from the successor before retiring either
- Register a checkout for SQL fixtures after publishing app files. Hold its lock during registration and cleanup
- Take the lease of a session before the lock of its checkout. An ending session holds its lease while it waits for that lock

## [04]-[LIBRARIES]

Paths below start at [crates](../crates/). Each category groups packages. The public package name is `zirbana-<package>` except for `definition/project`, published as `zirbana`.

| [INDEX] | [CATEGORY]       | [PACKAGES]                                 | [RESPONSIBILITY]                       |
| :-----: | :--------------- | :----------------------------------------- | :------------------------------------- |
|  [01]   | `definition`     | `project`, `bindings`                      | Model and builders                     |
|  [02]   | `definition`     | `configuration`, `resources`               | App access and connection types        |
|  [03]   | `infrastructure` | `deployment`, `placement`, `mcp`           | Resolution, execution and requests     |
|  [04]   | `infrastructure` | `provisioning`, `state`                    | Change graphs, claims and records      |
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

Saved changes state their address, action, dependencies, typed inputs, live prerequisites, data effect, cost and artifact. An input made by an earlier change names its producer and output. Values needed during execution alone are resolved then. A stale prerequisite stops the affected change and its dependents.

Controller responsibilities include schedules, drift, renewal and event delivery. A machine agent observes local workloads and applies host operations. A client can drive a one-off change without either role. A plan that requires continuing work must identify where the work runs after the client exits. [Roadmap](ROADMAP.md) specifies the remaining implementation and [releases](design/releases.md) defines the recovery contract.
