# [ARCHITECTURE]

Zirbana is one executable built from Rust libraries. The executable reads a team's definition and changes the environments it describes. Each library also works in a program that has no definition.

## [01]-[FROM_DEFINITION_TO_EFFECT]

[CLI](../cli/README.md) and [MCP server](../crates/infrastructure/mcp/README.md) run the same requests of [`deployment`](../crates/infrastructure/deployment/README.md). The TypeScript, Python and .NET SDKs start the `zirbana` executable for commands, queue workers and test databases, so that each behavior exists once.

`zirbana apply production` takes these steps. `zirbana plan production` ends after the fifth.

1. Evaluate. Node or Python runs `backend.ts` or `backend.py`, which writes a JSON document and the source line of each declaration
2. Check. `definition/project` decodes the document and reports every broken rule at its line. SDK and engine must have the same version
3. Resolve. `placement` finds the service that serves each app request, from the definition and recorded names alone
4. Observe and assign. `deployment` reads state, accounts, registries and machines. `placement` then chooses a machine for each workload
5. Decide. `deployment` compares the declaration, the record and the live object of each address, and `provisioning` orders the changes in a graph
6. Claim. `state` claims what the graph writes and reads. If a claimed address changed since it was read, the run stops before the first change
7. Change. Each change starts once those it needs are done, calls the library of its subject and records the result at its address
8. Commit. Each app records its release after its processes and routes are in place, whatever happens to other apps

In step 5, an app built from source is known by the digest of its files. The image is built in step 7, so a plan needs no build. When part of an app fails, that app returns to its previous version if it had one, and the others continue.

Other commands use the same parts:

| [INDEX] | [COMMAND]                   | [DIFFERENCE]                                                                                 |
| :-----: | :-------------------------- | :------------------------------------------------------------------------------------------- |
|  [01]   | `apply --plan <file>`       | Decides again from what is live, and runs only the changes that were reviewed                |
|  [02]   | `apply` without environment | Runs services and daemons on this computer, `machine:local`. Each checkout has its own state |
|  [03]   | `up`, `exec`                | Also on `machine:local`. A lease process removes what a session started once nobody holds it |
|  [04]   | `rollback`                  | Recorded releases replace the declared apps. Machines and networks stay as declared          |
|  [05]   | `destroy`                   | Decides from records and live objects, as the definition no longer names what has to go      |
|  [06]   | `delivery`                  | `code-hosts` checks out one exact commit, which is then applied                              |
|  [07]   | `generate`                  | Ends after step 2. `definition/configuration` writes the file each app imports               |

Zirbana has no server. What continues after a command is a unit of `systemd` or `launchd` that starts a copy of the engine: the relay of messages between databases, the backup timer, and a timer that removes expired containers. The engine copies itself to a machine when one of them, or the readiness probe of a daemon, needs it there.

[Releases](design/releases.md) describes plans, claims and rollback in detail, and [Development](design/development.md) the local sessions.

## [02]-[DECISIONS]

Change a decision in the package that owns it. Paths start at [`crates/`](../crates/).

| [INDEX] | [DECISION]                                          | [OWNER]                       | [START_READING]                                    |
| :-----: | :-------------------------------------------------- | :---------------------------- | :------------------------------------------------- |
|  [01]   | Fields, names, addresses and rules of a definition  | `definition/project`          | `project.rs`, `reference.rs`                       |
|  [02]   | Builder functions of the TypeScript and Python SDKs | `definition/bindings`         | `builders.rs`                                      |
|  [03]   | Place and content of the file an app imports        | `definition/configuration`    | `location.rs`, then the file of the language       |
|  [04]   | Service of a request, machine of a workload         | `infrastructure/placement`    | `placement.rs`, `scheduling.rs`                    |
|  [05]   | What a change to chosen apps includes and affects   | `infrastructure/placement`    | `selection.rs`                                     |
|  [06]   | Whether an address changes and what it interrupts   | `infrastructure/deployment`   | `changes.rs`                                       |
|  [07]   | Which changes a run has, and their order            | `infrastructure/deployment`   | `apply/graph.rs`, `development/graph.rs`           |
|  [08]   | What a change does at its address                   | `infrastructure/deployment`   | `apply.rs`, `development/start.rs`, `suppliers.rs` |
|  [09]   | Whether a request is done, resumed or refused       | `infrastructure/provisioning` | `record.rs`, `supplier.rs`                         |
|  [10]   | Who can write an address                            | `infrastructure/state`        | `environment.rs`                                   |
|  [11]   | Whether an object of a supplier is ours             | `cloud/accounts`              | `supplier.rs`                                      |
|  [12]   | Arguments of a command and an MCP tool              | `infrastructure/deployment`   | `requests.rs`                                      |
|  [13]   | How a process starts, restarts, logs and stops      | `hosts/service-manager`       | `supervision.rs`                                   |

After a change to the definition model, run `cargo xtask generate`, which writes the SDK builders.

## [03]-[RULES]

### [03.1]-[BOUNDARIES]

Only `bindings`, `configuration`, `placement`, `deployment` and `mcp` know the definition model. Every other library takes plain values, as one that reads a definition cannot serve a program without one. `state` and `provisioning` accept any address type for the same reason.

Terms a definition shares with a library come from that library, such as the restart policy from `service-manager`. Each stands in a module that builds without the library's client, so a program that only reads definitions compiles none.

One address names a thing in definitions, plans, records, claims and reports, such as `app:shop/database:db`. A claim on an address covers everything below it. Give a part its own address when it can fail, wait or go by itself, because results are kept per address.

### [03.2]-[EFFECTS]

Record a request before you send it, when repeating it can do harm. A supplier can accept an order and lose the reply, and a second order is a second machine on the bill. `Step` of `provisioning` records first. The next run then finds the object by its owner, or sends the order again where `Supplier::replay` says that this is safe. Where neither works, the request stays open until an operator decides with [`state settle`](../cli/README.md#043-order_without_answer). Containers, schemas and host services need no such record, as their live state can be read and compared.

Prove that an object is ours before you change it. Somebody else can own an object with the same name, so a name proves nothing. The proof is the recorded native ID, together with the owner mark where the supplier has one. Objects read through `existing` are recorded without an owner, and `Supplier` refuses to change or remove them.

Check the claim before an effect that cannot be repeated. Another run can take over after `state unlock`, or when a claim in a shared store was not renewed for a minute. The former holder learns of it at its next write to `state`, or from `require_current`. `execute` asks before each step, and `Claim::fenced` before each write to a Docker engine. An order that a supplier accepted goes on, and the new holder finds it open in the records.

Pass what a change makes to the next one as an output of the graph. No change reads a native identity, an address or a host key back from the state within a run, as it could meet a value of another change, and the plan could not show what it waits for. A native identity is an output of the change that made the object. The address of a machine comes from its supplier at the first login, and its host key from the connection that showed it. The state holds them for later runs, which read it once, when they start.

### [03.3]-[OUTCOMES]

Keep what you could not read apart from what does not exist. If a failed read counted as absence, the engine would create a second object, and a missing price would look free. What depends on the unread object waits, and the rest continues. `apply` removes undeclared apps, routes and containers only in a run for the whole environment that could read everything.

Return completed, failed and waiting work together. One failure holds back what needs it, and its report says what was done and what waits.

Removing a declaration deletes [no data](design/definition.md#022-protection), as it can be a mistake and data does not come back. An operator has to name what goes.

Keep a cache entry, an image or an engine copy while something refers to it. A limit on size or count deletes what a rollback needs, or keeps what nothing needs.

### [03.4]-[SECRETS]

Pass a secret as `SecretString` or in `Outputs::secrets`, as everything in the `work` of a change is printed. [Readers](design/security.md#02-readers) lists where secrets end up.

## [04]-[LIBRARIES]

`crates/` groups the packages by field. A package is published as `zirbana-<name>`, and `definition/project` as `zirbana`. Suppliers are Cargo features that are off by default.

| [INDEX] | [PACKAGE]                                                                        | [RESPONSIBILITY]                                    |
| :-----: | :------------------------------------------------------------------------------- | :-------------------------------------------------- |
|  [01]   | [`definition/project`](../crates/definition/project/README.md)                   | Definition as typed values, with rules and schema   |
|  [02]   | [`definition/bindings`](../crates/definition/bindings/README.md)                 | TypeScript and Python builders from a JSON Schema   |
|  [03]   | [`definition/configuration`](../crates/definition/configuration/README.md)       | Typed access to variables and SQL queries of an app |
|  [04]   | [`definition/resources`](../crates/definition/resources/README.md)               | Connection types that Rust libraries can share      |
|  [05]   | [`infrastructure/placement`](../crates/infrastructure/placement/README.md)       | Services, machines and connections of a definition  |
|  [06]   | [`infrastructure/provisioning`](../crates/infrastructure/provisioning/README.md) | Resumable changes in one dependency graph           |
|  [07]   | [`infrastructure/state`](../crates/infrastructure/state/README.md)               | Claimed values in files, buckets or PostgreSQL      |
|  [08]   | [`infrastructure/deployment`](../crates/infrastructure/deployment/README.md)     | Operations on an environment or this computer       |
|  [09]   | [`infrastructure/mcp`](../crates/infrastructure/mcp/README.md)                   | Those operations as tools for an agent              |
|  [10]   | [`infrastructure/code-hosts`](../crates/infrastructure/code-hosts/README.md)     | GitHub branches, pull requests and exact checkouts  |
|  [11]   | [`cloud/accounts`](../crates/cloud/accounts/README.md)                           | Supplier clients and the `Supplier` contract        |
|  [12]   | [`cloud/compute`](../crates/cloud/compute/README.md)                             | Machines, disks, images, addresses and offers       |
|  [13]   | [`cloud/costs`](../crates/cloud/costs/README.md)                                 | Catalog prices and billed charges                   |
|  [14]   | [`containers/build`](../crates/containers/build/README.md)                       | Images from Node, Python, .NET, Rust and files      |
|  [15]   | [`containers/registry`](../crates/containers/registry/README.md)                 | Images copied by digest between registries          |
|  [16]   | [`containers/docker`](../crates/containers/docker/README.md)                     | Containers, networks and volumes of a project       |
|  [17]   | [`databases/postgres`](../crates/databases/postgres/README.md)                   | PostgreSQL servers, roles, schemas and archives     |
|  [18]   | [`databases/valkey`](../crates/databases/valkey/README.md)                       | Valkey and Redis servers, users and snapshots       |
|  [19]   | [`databases/managed-databases`](../crates/databases/managed-databases/README.md) | Database servers and pools that a cloud runs        |
|  [20]   | [`storage/object-storage`](../crates/storage/object-storage/README.md)           | Buckets, access, lifecycle and transfers            |
|  [21]   | [`storage/backup`](../crates/storage/backup/README.md)                           | Dated archives in object storage                    |
|  [22]   | [`networking/virtual-networks`](../crates/networking/virtual-networks/README.md) | Cloud networks, routes, NAT gateways and firewalls  |
|  [23]   | [`networking/mesh-networks`](../crates/networking/mesh-networks/README.md)       | Tailscale and NetBird peers, keys and routes        |
|  [24]   | [`networking/dns`](../crates/networking/dns/README.md)                           | Zones, records and proof of their propagation       |
|  [25]   | [`networking/reverse-proxy`](../crates/networking/reverse-proxy/README.md)       | Traefik routes, traffic switches and certificates   |
|  [26]   | [`networking/edge`](../crates/networking/edge/README.md)                         | Tunnels and cache rules in front of an origin       |
|  [27]   | [`hosts/machine`](../crates/hosts/machine/README.md)                             | Commands, files and Docker setup, here or over SSH  |
|  [28]   | [`hosts/ssh`](../crates/hosts/ssh/README.md)                                     | SSH commands, subsystems and forwarding             |
|  [29]   | [`hosts/service-manager`](../crates/hosts/service-manager/README.md)             | Services and timers of `systemd` and `launchd`      |
|  [30]   | [`hosts/leases`](../crates/hosts/leases/README.md)                               | Resources that go after their last holder           |
|  [31]   | [`hosts/lima`](../crates/hosts/lima/README.md)                                   | Linux virtual machines on a Mac                     |
|  [32]   | [`hosts/filesystem`](../crates/hosts/filesystem/README.md)                       | Atomic replacement, locks, downloads and caches     |
|  [33]   | [`hosts/terminal`](../crates/hosts/terminal/README.md)                           | Process groups, terminals and standard streams      |
|  [34]   | [`messaging/jobs`](../crates/messaging/jobs/README.md)                           | Queues, workflows and streams in PostgreSQL         |
|  [35]   | [`observability/telemetry`](../crates/observability/telemetry/README.md)         | OpenTelemetry receipt, storage, queries and export  |
|  [36]   | [`observability/monitoring`](../crates/observability/monitoring/README.md)       | Probes, objectives and alerts                       |
|  [37]   | [`security/secret-stores`](../crates/security/secret-stores/README.md)           | Secrets of a Doppler config                         |

Some libraries do more than a deployment uses, such as ordering hosted Valkey servers or enrolling mesh peers. The [design](design/) of each subject says what a deployment does.

## [05]-[NOT_BUILT]

- Controller for schedules, drift and renewal without a client. Every change must stay possible from a client alone, as a team starts on a laptop
- Plans that need continuing work must name the machine or host it runs on, as that work ends with its host
