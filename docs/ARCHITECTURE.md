# [ARCHITECTURE]

Zirbana composes independent Rust libraries into one `zirbana` executable. Programs can publish records with [`zirbana-dns`][dns] without a backend definition. Deployments use the same library after resolving routes to zones and addresses.

## [01]-[FROM_DEFINITION_TO_EFFECT]

### [01.1]-[REQUESTS]

[`zirbana_deployment::requests::each`](../crates/infrastructure/deployment/requests.rs) lists operations for the [CLI](../cli/README.md), [MCP server][mcp] and [SDK generator](../xtask/sdks.rs). Each `Operation` defines its arguments, effect, project requirements and output type. [TypeScript, Python and .NET](SHAPE.md#05-operations) exchange JSON with the executable. Job workers and fixtures use separate protocols.

CLI commands select a runtime from [the terminal library](../crates/hosts/terminal/program.rs), which maps errors to process exit codes. [Rust callers][deployment] supply a `Host` for the checkout, paths and engine and a `Run` for cancellation, deadlines, concurrency and progress.

[`Request`](../crates/infrastructure/deployment/README.md#04-own_interface) sends typed reports through `Reply`. `requests::invoke` collects one report, a list or the latest session update. A `Command` such as `exec` uses process streams in the CLI. SDKs and MCP capture its output and exit status or interruption in `Execution`.

SDK calls and MCP tools return an [`OperationResult`](design/releases.md#031-results). Rust callers of `requests::invoke` receive a JSON value or an error with any partial value. For a recorded run, `releases::runs::RunReport` separates the outcome of the worker from the success of the request to follow it.

### [01.2]-[DEFINITIONS]

`zirbana init` uses [build discovery][build] to find apps and writes a starting definition. For operations that require a project, `requests::Project::resolve` searches upward for the nearest definition, such as `backend.ts`. `Definition::load` runs it with the tools of its language in `Host::root` to [evaluate it](design/definition.md#01-evaluation) and read the document and source positions.

[`Project::from_json`][project] checks SDK compatibility on decode, then compiles the declarations. `deployment` attaches source positions to errors where available. Rust callers can construct a document and use `Document::compile` directly.

Rust callers pass `Project::document()` to `plan::inspect` or `releases::apply`. For a named environment, [a proposal][deployment] lets callers inspect and apply changes in the same process. The registered `apply` request adds a [run journal and worker](#035-execution_owners).

### [01.3]-[NAMED_ENVIRONMENTS]

`zirbana plan production` proposes changes for one environment. `zirbana apply production` plans and executes them.

1. `deployment` reads recorded state. `placement` resolves app requests to service instances and finds dependencies of selected apps
2. `deployment` observes accounts, registries and machines. `placement` assigns workloads using capacity, existing data and reachability
3. `deployment` compares declarations, records and live observations to build a graph of changes and compute its claim scope
4. On apply, `deployment` takes a claim through `state`. Changes to records in scope stop execution before any graph step
5. `provisioning` schedules independent steps concurrently. `deployment` calls the library for each step and records changes by address
6. `deployment` records each app's release after installing its processes and switching its routes

When a firewall blocks operator access, `apply` can claim and update access rules before observing machines and planning further changes.

Planning identifies source inputs by digest. Saving a [deployment plan](design/releases.md#01-plans) can publish inputs to a registry. With `apply --plan`, fresh observations produce a graph for comparison with the saved one. Only reviewed changes can proceed, including those left after an interruption. `apply` builds missing images.

### [01.4]-[LOCAL_WORK]

`deployment::development` builds a graph per checkout and uses the same `provisioning` scheduler. Local claims coordinate changes. Session [leases][leases] keep temporary resources until the last holder releases them.

- `apply` leaves services, containers and daemons installed after the command ends
- `up` starts apps with their dependencies and follows edits
- `exec` runs a command with an app's settings and connections without starting the app
- `internal hold` leases services or a running app to the tests of any language. The session process shares servers between them

[Development](design/development.md#02-what_stays) describes which resources survive cleanup.

## [02]-[DECISIONS]

Package paths start at `crates/`.

| [INDEX] | [DECISION]                                    | [OWNER]                       | [SOURCE]                                        |
| :-----: | :-------------------------------------------- | :---------------------------- | :---------------------------------------------- |
|  [01]   | Schema, addresses and reference rules         | `definition/project`          | `project.rs`, `reference.rs`                    |
|  [02]   | Definition builders and operation bindings    | `definition/bindings`         | `builders.rs`, `operations.rs`                  |
|  [03]   | App readers and generated file paths          | `definition/configuration`    | `discovery.rs`, `generated_files.rs`            |
|  [04]   | Operation registry and result types           | `infrastructure/deployment`   | `requests.rs`, `requests/results.rs`            |
|  [05]   | Services, app selection and host assignment   | `infrastructure/placement`    | `services.rs`, `selection.rs`, `scheduling.rs`  |
|  [06]   | Checkout sessions and local changes           | `infrastructure/deployment`   | `development.rs`, `development/graph.rs`        |
|  [07]   | Observations and saved plans                  | `infrastructure/deployment`   | `plan.rs`, `plan/executable.rs`                 |
|  [08]   | Changes, ordering and claim scope             | `infrastructure/deployment`   | `changes.rs`, `plan/graph.rs`                   |
|  [09]   | Graph execution and supplier receipts         | `infrastructure/provisioning` | `execution.rs`, `record.rs`, `supplier.rs`      |
|  [10]   | Claims, stored values and transfers           | `infrastructure/state`        | `claim.rs`, `environment/transfer.rs`           |
|  [11]   | Supplier scope, native identity and ownership | `cloud/accounts`              | `resource.rs`, `supplier.rs`                    |
|  [12]   | Releases and rollback                         | `infrastructure/deployment`   | `releases/apply.rs`, `releases/rollback.rs`     |
|  [13]   | Recovery and removal of data                  | `infrastructure/deployment`   | `continuity.rs`, `retirement.rs`                |
|  [14]   | Run journal and retained inputs               | `infrastructure/deployment`   | `releases/runs.rs`, `releases/runs/source.rs`   |
|  [15]   | Controller membership and duties              | `infrastructure/deployment`   | `controller/{membership,duties}.rs`             |
|  [16]   | Workload history and container supervision    | `infrastructure/deployment`   | `application/workloads/{journal,command}.rs`    |
|  [17]   | Volume ownership and directory selection      | `infrastructure/deployment`   | `containers/volumes/{records,selection}.rs`     |
|  [18]   | What a container belongs to                   | `infrastructure/deployment`   | `host/ownership.rs`                             |
|  [19]   | Directory changes and package updates         | `hosts/machine`               | `mounts/directories.rs`, `maintenance.rs`       |
|  [20]   | Services, timers and process lifetimes        | `hosts/service-manager`       | `service.rs`, `supervision.rs`                  |
|  [21]   | Leases and shared resources                   | `hosts/leases`                | `server.rs`, `pool.rs`                          |
|  [22]   | Fixtures and their servers                    | `infrastructure/deployment`   | `development/fixtures.rs`                       |

## [03]-[RULES]

### [03.1]-[BOUNDARIES]

`bindings`, `configuration`, `placement`, `deployment` and `mcp` use the project model. Libraries that operate resources take their own request types. `state` and `provisioning` accept the caller's address type. Schema features let definitions use PostgreSQL settings and supervisor restart policies without building their clients.

Apps name connections with stable keys. Local settings and named environments select service instances. Backend defaults and environment overrides select hosted services by category. Suppliers own native requests, comparisons and replay guarantees. A valid definition can request an [unsupported operation](SHAPE.md#02-unsupported_choices).

[References](design/definition.md#04-references) can select properties of another declaration. `project` defines valid properties and encodings. `placement` assigns processes with internal references to the same machine. For remote self-hosted services and proxy backends, it finds [private paths](design/networks.md#04-private_paths) in both directions. Before giving a container a remote service address, `deployment` tries the required ports from the container network.

`zirbana generate` uses `configuration` to write [app readers](design/definition.md#06-app_access) for declared settings and resources. Apps from existing images or Dockerfiles read variables directly.

`cargo xtask generate` updates SDKs from Rust sources. It uses `bindings` for the definition builders of TypeScript, Python, C# and Rust and for SDK operation bindings, `configuration` for shared connection types and `jobs` for the worker protocol identifier.

### [03.2]-[EFFECTS]

One typed address identifies a resource in plans, records, claims and reports. Give a part its own address when it can fail, wait or change independently. `state` keeps values by address in local files, object storage or PostgreSQL.

Every container names what it belongs to in the label `zirbana.component`, so commands can identify it after the state is lost. The label holds the address of a container, process or service. Containers that share an owner extend it. `app:shop/process:web/replica:2` is the second replica and `instance:main/container:pgbouncer` the pooler beside a PostgreSQL server. The proxy carries `ingress`, and a tunnel connector carries the address of its tunnel. Tasks and scheduled runs carry the address of their process and differ by container name.

Whole deployments claim the environment. Deployments of selected apps normally [claim](design/releases.md#04-claims_and_state) addresses they write and protect dependencies they read. Pending machine recovery can require an environment claim even for selected apps. Claiming `app:shop` covers `app:shop/bucket:media` and other descendants. Shared `bucket:media` falls outside the app's scope.

Workers check claims before graph steps and state writes. Suppliers can finish accepted orders after a claim ends. Record requests before dispatch when a repeat can duplicate an order or change data. After a [lost reply](design/providers.md#04-lost_replies), `provisioning` consults the receipt, supplier status and live object. Orders can repeat only within a supplier's replay guarantee. Unresolved orders can require an operator to run [`state settle`](../cli/README.md#043-order_without_answer).

Before looking up a recorded object or retrying an order, `Supplier` checks the provider, known region and zone, and access to any recorded account. A conflict leaves the object unread. When the supplier finds an object, its account and location must agree where known. To change it, the native ID, immutable identity and any required [ownership mark](design/providers.md#03-ownership) must match the record. `existing` refers to an externally managed object. `adopt` takes over management.

Graph outputs pass identities, endpoints and credentials between steps. Inputs require their producers to succeed. Order alone (`after`) lets a step proceed once its predecessor finishes, even on failure. State keeps recorded results for later runs.

For each partition, [`state move`](design/definition.md#05-stores) stages the destination, transfers nested partitions, marks the origin as moved and activates the destination. `deployment` copies retained inputs before transferring release records and run journals. It removes the originals after moving the run queue. An interruption can leave partitions in both stores. Repeating the move resumes the transfer.

### [03.3]-[OUTCOMES]

Plans distinguish unread resources from absent ones. Partial plans cannot be saved. Direct `apply` can release independent apps while dependent changes wait. Rust callers inspect `Applied.outcome` for failed and withheld changes even when the call returns `Ok`. Removing undeclared workloads during `apply` requires complete observations and placement for the whole environment.

After a failed traffic switch, `deployment` tries to restore previous processes and routes. [Rollback](design/releases.md#05-rollback) selects a retained release and uses current machines, services and secrets. Committed schema changes and task effects survive.

[Data recovery](design/backup-and-movement.md#05-recovery) needs surviving data or a readable backup, a compatible destination and evidence of ownership. For a named volume on a data disk, `deployment` records the project, volume, Docker name and directory on that disk. After [state loss](design/machines.md#073-lost_state), a matching disk identity and filesystem UUID let it recover the directory even when Docker lost the mount.

Removing a declaration leaves durable data in place. `destroy --delete` names retained resources to delete, subject to protection and other consumers. Keep images, captured source and engine copies while releases or operations refer to them.

### [03.4]-[SECRETS]

Application values, supplier credentials and state credentials have [separate sources](design/security.md#011-sources). Plans display each step's work. Keep credentials in `SecretString` or `Outputs::secrets`. `deployment` resolves [program values](design/definition.md#041-program_values) for a target process when building its environment.

### [03.5]-[EXECUTION_OWNERS]

`apply` submits a run, as does executing a reviewed plan with `--apply`. Operations such as `backup prune --apply` run directly. A run ID identifies the operation across attempts. Release IDs identify app or environment revisions.

Clients store the evaluated definition and request before queuing the run. Named runs archive the working tree and SQL inputs for apps in the environment. Local runs reopen the original checkout. An interrupted submission can leave unused inputs.

By default clients start and follow a worker on their own computer. `apply --detach` starts the worker and returns a receipt. `apply --handoff` returns a receipt and leaves the run for an enrolled [controller](design/releases.md#041-controllers). Handoff requires a named environment and shared state. Workers use their own access to machines and accounts.

- Leadership claims select one controller per environment. Standbys can take over when a claim ends
- Journal claims let one worker advance a run. Clients can follow events or request cancellation independently
- Resource claims coordinate changes to the environment across runs and direct commands

Workers buffer progress before appending events to the journal. A worker can die after a change takes effect and before its event reaches state. [Resuming](design/releases.md#03-interruption) continues the event sequence and uses recorded requests, receipts and live observations to recover work. Workers reopen the retained definition with the current state store and its credential sources. Without a saved plan, the retained definition can replace a newer release.

[GitHub delivery](design/releases.md#06-delivery) uses `code-hosts` to check out a commit and deploys in the delivery process. For whole-environment releases, production delivery and named runs retain the definition and source under the deployment claim before executing the graph. A direct library deployment can leave a release without those inputs.

When a worker loses its claim, the leader can take over the pending run. It can dispatch a new deployment even when the inputs from the last whole-environment release are missing. Periodic duties need those inputs to dispatch due commands, inspect drift, attempt repairs, evaluate queue and backup alerts and maintain machines.

[Host supervisors](design/processes.md#05-host_supervisors) run liveness probes, outbox relays, backups, telemetry collectors and monitors independently of the leader. Controller enrollment updates the environment monitor's [heartbeat requirements](design/observability.md#044-heartbeats).

For [scheduled and requested containers](design/processes.md#041-scheduled_and_requested_runs), a host worker records the container ID before dispatch and saves the outcome and available output for the workload journal. During [maintenance](design/machines.md#031-upkeep), package commands save their results on the machine so recovery can skip completed commands after systemd removes the unit.

## [04]-[LIBRARIES]

Each library has its own API and Cargo features. Packages use `zirbana-<name>`, with `zirbana` for the project model and `zirbana-cli` for the executable.

Rust callers choose supplier features per library and can enroll mesh peers or order hosted Valkey servers directly. [Designs](design/) distinguish library operations from deployment support.

- Definitions · [Project model][project] · [Builders][bindings] · [App access][configuration] · [Connection types][resources] · [Test fixtures][fixtures]
- Infrastructure · [Deployment][] · [Placement][] · [Provisioning][] · [State][] · [MCP][] · [Code hosts][code-hosts]
- Cloud · [Accounts][accounts] · [Compute][compute] · [Costs][costs]
- Containers · [Builds][build] · [Registries][registry] · [Docker][docker]
- Databases · [PostgreSQL][postgres] · [Valkey][valkey] · [Managed databases][managed-databases]
- Storage · [Object storage][object-storage] · [Backups][backup]
- Networking · [Virtual networks][virtual] · [Mesh networks][mesh] · [DNS][dns] · [Reverse proxy][proxy] · [Edge services][edge]
- Hosts · [Machines][machine] · [SSH][ssh] · [Services][service] · [Leases][leases] · [Lima][lima] · [Files][files] · [Terminal][terminal]
- Messaging · [Queues, workflows and streams][jobs]
- Observability · [Telemetry][telemetry] · [Monitoring][monitoring]

[project]: ../crates/definition/project/README.md
[bindings]: ../crates/definition/bindings/README.md
[configuration]: ../crates/definition/configuration/README.md
[resources]: ../crates/definition/resources/README.md
[fixtures]: ../crates/definition/fixtures/README.md
[deployment]: ../crates/infrastructure/deployment/README.md
[placement]: ../crates/infrastructure/placement/README.md
[provisioning]: ../crates/infrastructure/provisioning/README.md
[state]: ../crates/infrastructure/state/README.md
[mcp]: ../crates/infrastructure/mcp/README.md
[code-hosts]: ../crates/infrastructure/code-hosts/README.md
[accounts]: ../crates/cloud/accounts/README.md
[compute]: ../crates/cloud/compute/README.md
[costs]: ../crates/cloud/costs/README.md
[build]: ../crates/containers/build/README.md
[registry]: ../crates/containers/registry/README.md
[docker]: ../crates/containers/docker/README.md
[postgres]: ../crates/databases/postgres/README.md
[valkey]: ../crates/databases/valkey/README.md
[managed-databases]: ../crates/databases/managed-databases/README.md
[object-storage]: ../crates/storage/object-storage/README.md
[backup]: ../crates/storage/backup/README.md
[virtual]: ../crates/networking/virtual-networks/README.md
[mesh]: ../crates/networking/mesh-networks/README.md
[dns]: ../crates/networking/dns/README.md
[proxy]: ../crates/networking/reverse-proxy/README.md
[edge]: ../crates/networking/edge/README.md
[machine]: ../crates/hosts/machine/README.md
[ssh]: ../crates/hosts/ssh/README.md
[service]: ../crates/hosts/service-manager/README.md
[leases]: ../crates/hosts/leases/README.md
[lima]: ../crates/hosts/lima/README.md
[files]: ../crates/hosts/filesystem/README.md
[terminal]: ../crates/hosts/terminal/README.md
[jobs]: ../crates/messaging/jobs/README.md
[telemetry]: ../crates/observability/telemetry/README.md
[monitoring]: ../crates/observability/monitoring/README.md

### [04.1]-[DISTRIBUTIONS]

[Release builds](../.github/workflows/release.yml) can produce a private `install-<version>` bundle without publishing packages. Developers and runners can [install](../README.md#01-start) the CLI and language SDKs from it without a Zirbana checkout.

Bundles include Linux x64, Linux ARM64 and macOS ARM64 executables. Python wheels include the engine, npm uses platform packages and `Zirbana.Engine` includes .NET runtime assets. `Zirbana` on .NET and `zirbana-resources` in Rust supply app connection types without the engine. Rust libraries come from the source tree.

[Remote installation](../cli/README.md#016-installation) uses a matching static Linux executable, staged assets or a release download. `ZIRBANA_ENGINE_ASSETS` can point to the bundle's `engines` directory with its `SHA256SUMS`.

`controller update` stages Linux builds for the enrolled architectures in shared state. Each controller fetches the builds by digest, activates its executable and the updated definition together and restarts. Moving state requires [enrolling controllers again](../crates/infrastructure/deployment/README.md#013-controllers).

## [05]-[NOT_BUILT]

- Automatic failover of data and routes requires spare capacity, a current copy, a path to consumers and a way to stop writes on the former host
