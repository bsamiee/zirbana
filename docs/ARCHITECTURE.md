# [ARCHITECTURE]

Zirbana composes independent Rust libraries into one `zirbana` executable. Programs can publish records with [`zirbana-dns`][dns] without a backend definition. Deployments use the same library after resolving routes to zones and addresses.

## [01]-[FROM_DEFINITION_TO_EFFECT]

### [01.1]-[REQUESTS]

`deployment::requests` registers each operation's arguments, effect, project requirements and result type. [CLI commands](../cli/README.md), [MCP tools][mcp] and [SDK bindings](SHAPE.md#05-operations) derive from this registry. TypeScript, Python and .NET exchange JSON with the executable. Job workers and fixtures use separate protocols.

[`Request`](../crates/infrastructure/deployment/README.md#04-own_interface) sends typed reports through `Reply`. `requests::invoke` collects one report, a list or the latest session update. `Run` reports progress separately. `Command` operations such as `exec` use process streams and exit status.

SDK operation calls and MCP tools return an [`OperationResult`](design/releases.md#031-results). An `apply` call can return a receipt. A successful `run follow` can report a failed run. The run journal stores JSON. Its public schema uses `ApplyReport` for successful results and any partial result after failure or cancellation.

### [01.2]-[DEFINITIONS]

`zirbana init` uses [build discovery][build] to find apps and writes a starting definition. For project operations, `deployment` searches upward for the nearest `backend.ts` or `backend.py`. Node or Python [evaluates the definition](design/definition.md#01-evaluation) and returns a document and source positions.

[`Project::from_json`][project] checks SDK compatibility on decode, then compiles the declarations. `deployment` attaches source positions to errors where available. Rust callers can construct a document and use `Document::compile` directly.

[Deployment][deployment] exposes `plan::inspect` and `rollout::apply` to work with a document and a `Host` in the caller's process. Calling `apply` through the registry adds a [run journal and worker](#035-execution_owners).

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

[Development](design/development.md#02-what_stays) describes which resources survive cleanup.

## [02]-[DECISIONS]

Package paths start at `crates/`.

| [INDEX] | [DECISION]                                    | [OWNER]                       | [SOURCE]                                        |
| :-----: | :-------------------------------------------- | :---------------------------- | :---------------------------------------------- |
|  [01]   | Schema, addresses and reference rules         | `definition/project`          | `project.rs`, `reference.rs`                    |
|  [02]   | Definition builders and operation bindings    | `definition/bindings`         | `bindings.rs`, `operations.rs`                  |
|  [03]   | App readers and generated file paths          | `definition/configuration`    | `discovery.rs`, `generated_files.rs`            |
|  [04]   | Operation registry and result types           | `infrastructure/deployment`   | `requests.rs`, `requests/results.rs`            |
|  [05]   | Services, app selection and host assignment   | `infrastructure/placement`    | `services.rs`, `selection.rs`, `scheduling.rs`  |
|  [06]   | Checkout sessions and local changes           | `infrastructure/deployment`   | `development.rs`, `development/graph.rs`        |
|  [07]   | Observations and saved plans                  | `infrastructure/deployment`   | `plan.rs`, `plan/executable.rs`                 |
|  [08]   | Changes, ordering and claim scope             | `infrastructure/deployment`   | `changes.rs`, `apply/graph.rs`                  |
|  [09]   | Graph execution and supplier receipts         | `infrastructure/provisioning` | `execution.rs`, `record.rs`, `supplier.rs`      |
|  [10]   | Claims, stored values and transfers           | `infrastructure/state`        | `claim.rs`, `environment/transfer.rs`           |
|  [11]   | Supplier scope, native identity and ownership | `cloud/accounts`              | `resource.rs`, `supplier.rs`                    |
|  [12]   | Releases and rollback                         | `infrastructure/deployment`   | `apply.rs`, `rollback.rs`                       |
|  [13]   | Recovery and removal of data                  | `infrastructure/deployment`   | `continuity.rs`, `retirement.rs`                |
|  [14]   | Runs, controller leadership and host duties   | `infrastructure/deployment`   | `runs.rs`, `controller/runtime.rs`, `worker.rs` |
|  [15]   | Services, timers and process lifetimes        | `hosts/service-manager`       | `service.rs`, `supervision.rs`                  |

## [03]-[RULES]

### [03.1]-[BOUNDARIES]

`bindings`, `configuration`, `placement`, `deployment` and `mcp` use the project model. Libraries that operate resources take their own request types. `state` and `provisioning` accept the caller's address type. Schema features let definitions use PostgreSQL settings and supervisor restart policies without building their clients.

Apps name connections with stable keys. Local settings and named environments select service instances. Backend defaults and environment overrides select hosted services by category. Suppliers own native requests, comparisons and replay guarantees. A valid definition can request an [unsupported operation](SHAPE.md#02-unsupported_choices).

[References](design/definition.md#04-references) can select properties of another declaration. `project` defines valid properties and encodings. `placement` uses dependencies and [network reachability](design/networks.md#04-private_paths) to constrain assignment. Internal process references require both apps on one machine. Proxies need a path to each backend. Consumers need a path to private services on other machines.

`zirbana generate` uses `configuration` to write [app readers](design/definition.md#06-app_access) for declared settings and resources. Apps from existing images or Dockerfiles read variables directly.

`cargo xtask generate` updates SDKs from Rust sources. It uses `bindings` for TypeScript and Python definition builders and for SDK operation bindings, `configuration` for shared connection types and `jobs` for the worker protocol identifier.

### [03.2]-[EFFECTS]

One typed address identifies a resource in plans, records, claims and reports. Give a part its own address when it can fail, wait or change independently. `state` keeps values by address in local files, object storage or PostgreSQL.

Whole deployments claim the environment. Selected deployments [claim](design/releases.md#04-claims_and_state) addresses they write and protect dependencies they read. Claiming `app:shop` covers `app:shop/bucket:media` and other descendants. Shared `bucket:media` falls outside the app's scope.

Workers check claims before graph steps and state writes. Suppliers can finish accepted orders after a claim ends. Record requests before dispatch when a repeat can duplicate an order or change data. After a [lost reply](design/providers.md#04-lost_replies), `provisioning` consults the receipt, supplier status and live object. Orders can repeat only within a supplier's replay guarantee. Unresolved orders can require an operator to run [`state settle`](../cli/README.md#043-order_without_answer).

Before looking up a recorded object or retrying an order, `Supplier` checks the provider, known region and zone, and access to any recorded account. A conflict leaves the object unread. When the supplier finds an object, its account and location must agree where known. To change it, the native ID, immutable identity and any required [ownership mark](design/providers.md#03-ownership) must match the record. `existing` refers to an externally managed object. `adopt` takes over management.

Graph outputs pass identities, endpoints and credentials between steps. Inputs require their producers to succeed. Order alone (`after`) lets a step proceed once its predecessor finishes, even on failure. State keeps recorded results for later runs.

For each partition, [`state move`](design/definition.md#05-stores) stages the destination, transfers nested partitions, marks the origin as moved and activates the destination. `deployment` copies retained inputs before transferring release records and run journals. It removes the originals after moving the run queue. An interruption can leave partitions in both stores. Repeating the move resumes the transfer.

### [03.3]-[OUTCOMES]

Keep unread resources distinct from absent ones. Partial plans name missing observations and cannot be saved. Direct `apply` can release independent apps while dependent changes wait. `provisioning` reports completed, failed and withheld changes together. Removing undeclared workloads during `apply` requires complete observations and placement for the whole environment.

After a failed traffic switch, `deployment` restores previous processes and routes where available. [Rollback](design/releases.md#05-rollback) selects a retained app release and uses current machines, services and secrets. Committed schema changes and task effects survive. [Data recovery](design/backup-and-movement.md#05-recovery) needs surviving data or a readable backup, a compatible destination and evidence of ownership.

Removing a declaration leaves durable data in place. `destroy --delete` names retained resources to delete, subject to protection and other consumers. Keep images, captured source and engine copies while releases or operations refer to them.

### [03.4]-[SECRETS]

Application values, supplier credentials and state credentials have [separate sources](design/security.md#011-sources). Plans display each step's work. Keep credentials in `SecretString` or `Outputs::secrets`. `deployment` resolves [program values](design/definition.md#041-program_values) for a target process when building its environment.

### [03.5]-[EXECUTION_OWNERS]

Registered request `apply` and CLI operations with `--apply` submit a run. [Resuming](design/releases.md#03-interruption) keeps the run ID and event sequence across attempts. Release IDs identify app or environment revisions.

Named runs archive the working tree and declared SQL inputs. Local runs reopen the original checkout. The client stores the evaluated definition, request and any archive before queueing the run. An interrupted submission can leave unused inputs.

By default clients start and follow a worker on their own computer. `apply --detach` starts the worker and returns a receipt. `apply --handoff` returns a receipt and leaves the run for an enrolled [controller](design/releases.md#041-controllers). Handoff requires a named environment and shared state. Workers use their own access to machines and accounts.

- Leadership claims select one controller per environment. Standbys can take over when a claim ends
- Journal claims let one worker advance a run. Clients can follow events or request cancellation independently
- Resource claims coordinate changes to the environment across runs and direct commands

[GitHub delivery](design/releases.md#06-delivery) uses `code-hosts` to check out a commit and deploys in the delivery process. For whole-environment releases, production delivery and named runs retain the definition and source under the deployment claim before executing the graph. A direct library deployment can leave a release without those inputs.

Elected controllers can take over a pending run when its worker loses the claim. The leader needs the active whole release's inputs to dispatch due commands, inspect drift, attempt repairs, evaluate alerts and maintain machines. [Host supervisors](design/processes.md#05-host_supervisors) run separate units for outbox relays, backups and telemetry collection on their assigned machines.

## [04]-[LIBRARIES]

Each library has its own API and Cargo features. Packages use `zirbana-<name>`, with `zirbana` for the project model and `zirbana-cli` for the executable.

Rust callers choose supplier features per library and can enroll mesh peers or order hosted Valkey servers directly. [Designs](design/) distinguish library operations from deployment support.

- Definitions · [Project model][project] · [Builders][bindings] · [App access][configuration] · [Connection types][resources]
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
