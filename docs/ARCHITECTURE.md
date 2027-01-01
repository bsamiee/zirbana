# [ARCHITECTURE]

Zirbana composes independent Rust libraries into one `zirbana` executable. Programs can publish records with [`zirbana-dns`][dns] without a backend definition. Deployments use the same library after resolving routes to zones and addresses.

## [01]-[FROM_DEFINITION_TO_EFFECT]

### [01.1]-[REQUESTS]

[`zirbana_deployment::requests::each`](../crates/infrastructure/deployment/requests.rs) lists operations for the [CLI](../cli/README.md), [MCP server][mcp] and [SDK generator](../xtask/sdks.rs). Each request module declares its operations in one table. A row has the name, the effect and the arguments, what it opens for them (an environment, a checkout or a folder), the call it makes, the report and a description. [TypeScript, Python and .NET](SHAPE.md#05-operations) exchange JSON with the executable. Job workers and fixtures use separate protocols.

CLI commands select a runtime from [the terminal library](../crates/hosts/terminal/program.rs), which maps errors to process exit codes. [Rust callers][deployment] supply a `Host` for the checkout, paths and engine and a `Run` for cancellation, deadlines, concurrency and progress.

[An operation](../crates/infrastructure/deployment/README.md#04-own_interface) answers with one report, a list, a report that changes while it runs (`up`) or a process (`exec`). The CLI prints reports as they arrive and gives a process the terminal. `Request::invoke` collects the answer as JSON for SDKs and MCP, with the output and exit status of a process in `Execution`.

SDK calls and MCP tools return an [`OperationResult`](design/releases.md#031-results). Rust callers of `Request::invoke` receive that result with the typed outcome beside it. For a recorded run, `releases::runs::RunReport` separates the outcome of the worker from the success of the request to follow it.

### [01.2]-[DEFINITIONS]

`zirbana init` uses [build discovery][build] to find apps and writes a starting definition. For operations that require a project, `Request::open` searches upward for the nearest definition, such as `backend.ts`. `Definition::load` runs it with the tools of its language in `Host::root` to [evaluate it](design/definition.md#01-evaluation) and read the document and source positions.

[`Document::decode`][project] checks SDK compatibility, and `Document::compile` the rules of the declarations. `deployment` attaches source positions to errors where available. Rust callers can also construct the document that they compile.

Rust callers get a `Context` of this computer from `Run::open`, and an `Operator` of a named environment from `Run::operate`. `Operator::plan` answers with [a proposal][deployment], which callers inspect and apply in the same process. The registered `apply` request adds a [run journal and worker](#035-execution_owners).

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

| [INDEX] | [DECISION]                                    | [OWNER]                       | [SOURCE]                                       |
| :-----: | :-------------------------------------------- | :---------------------------- | :--------------------------------------------- |
|  [01]   | Schema, addresses and reference rules         | `definition/project`          | `project.rs`, `reference.rs`, `rules.rs`       |
|  [02]   | Definition builders and types of JSON Schemas | `definition/bindings`         | `builders.rs`, `types.rs`, `messages.rs`       |
|  [03]   | App readers and generated file paths          | `definition/configuration`    | `reader.rs`, `generated_files.rs`              |
|  [04]   | Operation registry and result types           | `infrastructure/deployment`   | `requests.rs`, `requests/answers.rs`           |
|  [05]   | Services, app selection and host assignment   | `infrastructure/placement`    | `services.rs`, `selection.rs`, `scheduling.rs` |
|  [06]   | Checkout sessions and local changes           | `infrastructure/deployment`   | `development/{state_machine,graph}.rs`         |
|  [07]   | Observations and saved plans                  | `infrastructure/deployment`   | `plan.rs`, `plan/executable.rs`                |
|  [08]   | Changes, ordering and claim scope             | `infrastructure/deployment`   | `changes.rs`, `plan/graph.rs`                  |
|  [09]   | Decision, order and execution of changes      | `infrastructure/provisioning` | `desired.rs`, `graph.rs`, `execution.rs`       |
|  [10]   | Claims, stored values and transfers           | `infrastructure/state`        | `claim.rs`, `tree.rs`                          |
|  [11]   | Supplier scope, native identity and ownership | `cloud/accounts`              | `orders.rs`, `resource.rs`, `supplier.rs`      |
|  [12]   | Releases and rollback                         | `infrastructure/deployment`   | `releases/{apply,redeployment}.rs`             |
|  [13]   | Recovery and removal of data                  | `infrastructure/deployment`   | `continuity.rs`, `retirement.rs`               |
|  [14]   | Records of runs and retained inputs           | `infrastructure/deployment`   | `releases/runs.rs`, `releases/runs/source.rs`  |
|  [15]   | Controller leadership and duties              | `infrastructure/deployment`   | `controller/{leadership,duties}.rs`            |
|  [16]   | Runs of commands and their history            | `infrastructure/deployment`   | `application/workloads.rs`                     |
|  [17]   | Volumes of an environment and their names     | `infrastructure/deployment`   | `state/volumes.rs`, `containers/volumes.rs`    |
|  [18]   | What a container belongs to                   | `infrastructure/deployment`   | `host/ownership.rs`                            |
|  [19]   | Directories of volumes and their owners       | `storage/volumes`             | `catalog.rs`, `directory.rs`                   |
|  [20]   | Units of systemd, services and timers         | `hosts/service-manager`       | `units.rs`, `service.rs`, `supervision.rs`     |
|  [21]   | Leases and shared resources                   | `hosts/leases`                | `server.rs`, `pool.rs`                         |
|  [22]   | Fixtures and their servers                    | `infrastructure/deployment`   | `development/fixtures.rs`                      |
|  [23]   | Rules of a host and the owners who share them | `hosts/firewall`              | `ruleset.rs`, `owners.rs`                      |
|  [24]   | Copies that start, return and leave           | `infrastructure/rollouts`     | `copies.rs`, `rollout.rs`                      |
|  [25]   | Updates and restarts of a host                | `hosts/maintenance`           | `maintenance.rs`, `updates.rs`                 |
|  [26]   | Ways from a program to a server               | `networking/reachability`     | `networks.rs`, `paths.rs`                      |
|  [27]   | Why an image or a former release stays        | `infrastructure/deployment`   | `state/{retention,plans}.rs`, `images.rs`      |
|  [28]   | Clusters, their namespace and their members   | `infrastructure/deployment`   | `clusters.rs`, `clusters/k3s.rs`               |
|  [29]   | Which containers an address names             | `infrastructure/deployment`   | `access.rs`                                    |
|  [30]   | Programs that hang, and their restarts        | `hosts/service-manager`       | `liveness.rs`                                  |
|  [31]   | Who may arrive over which protocol and ports  | `networking/reachability`     | `rules.rs`                                     |

## [03]-[RULES]

### [03.1]-[BOUNDARIES]

`bindings`, `configuration`, `placement`, `deployment` and `mcp` use the project model. Libraries that operate resources take their own request types. `state` and `provisioning` accept the caller's address type. Schema features let definitions use PostgreSQL settings and supervisor restart policies without building their clients.

Modules of `deployment` have an order, and new code imports from the modules before its own: `errors`, `host`, `accounts`, `definition`, `state`, `notes`, `operator`, `changes`, `machines`, `network`, `clusters`, `containers`, `filesystems`, `services`, `grants`, `continuity`, `suppliers`, `observation`, `application`, `retirement`, `plan`, `releases`, `rotation`, `development`, `inspection`, `access`, `controller`, `requests`. What a module tells a plan is a type of `notes`, so that every later module can write it. About ten of 2,400 imports between them still go the other way. Restores in `continuity` and tasks in `application` answer with the `Applied` of `releases`, and `containers/volumes` waits for copies with the types of `application/copies.rs`.

Apps name connections with stable keys. Local settings and named environments select service instances. Backend defaults and environment overrides select hosted services by category. Suppliers own native requests, comparisons and replay guarantees. `project` refuses a definition that contradicts itself. What a supplier takes, such as address ranges, boot disks and logins, stands in its library alone, and a plan asks `Supplier::review` before anything is ordered. A valid definition can still request an [unsupported operation](SHAPE.md#02-unsupported_choices).

[References](design/definition.md#04-references) can select properties of another declaration. `project` defines valid properties and encodings. `placement` assigns a program to a machine from which it reaches what it refers to, and prefers the same machine. For remote processes, self-hosted services and proxy backends, it finds [private paths](design/networks.md#04-private_paths) in both directions. Before giving a container a remote service address, `deployment` tries the required ports from the container network.

`zirbana generate` uses `configuration` to write [app readers](design/definition.md#06-app_access) for declared settings and resources. Apps from existing images or Dockerfiles read variables directly.

`cargo xtask generate` updates SDKs from Rust sources. It uses `bindings` for the definition builders of TypeScript, Python, C# and Rust, for SDK operation bindings and for the messages of the worker protocol that `jobs` declares, and `configuration` for shared connection types. The types of an app's messages and clients come from `bindings` too, which spells each language in one place.

### [03.2]-[EFFECTS]

One typed address identifies a resource in plans, records, claims and reports. Give a part its own address when it can fail, wait or change independently. `state` keeps values by address in local files, object storage or PostgreSQL.

Every container names what it belongs to in the label `zirbana.component`, so commands can identify it after the state is lost. The label holds the address of a container, process or service. Containers that share an owner extend it. `app:shop/process:web/replica:2` is the second replica, and `instance:main/container:pgbouncer` a pooler of a PostgreSQL server, beside the programs that use it. The proxy carries `ingress`, and a tunnel connector carries the address of its tunnel. Tasks and scheduled runs carry the address of their process and differ by container name.

Whole deployments claim the environment, except for what changes while a deployment runs, such as the condition of a machine, and for pool machines they put nothing on. Deployments of selected apps normally [claim](design/releases.md#04-claims_and_state) addresses they write and protect dependencies they read. Pending machine recovery can require an environment claim even for selected apps. Claiming `app:shop` covers `app:shop/bucket:media` and other descendants. Shared `bucket:media` falls outside the app's scope.

Workers check claims before graph steps, before state writes and after a step fails. Once the claim has ended, a worker reports that in place of the failure, as the next holder can have caused it. Suppliers can finish accepted orders after a claim ends. Record requests before dispatch when a repeat can duplicate an order or change data. After a [lost reply](design/providers.md#04-lost_replies), `provisioning` consults the receipt, supplier status and live object. Orders can repeat only within a supplier's replay guarantee. Unresolved orders can require an operator to run [`state settle`](../cli/README.md#043-order_without_answer).

Before looking up a recorded object or retrying an order, `Supplier` checks the provider, known region and zone, and access to any recorded account. A conflict leaves the object unread. When the supplier finds an object, its account and location must agree where known. To change it, the native ID, immutable identity and any required [ownership mark](design/providers.md#03-ownership) must match the record. `existing` refers to an externally managed object. `adopt` takes over management.

Graph outputs pass identities, endpoints and credentials between steps. Inputs require their producers to succeed. Order alone (`after`) lets a step proceed once its predecessor finishes, even on failure. State keeps recorded results for later runs.

For each environment, [`state move`](design/definition.md#05-stores) hands the environment to `infrastructure/state`, which moves everything below it as one tree. A live claim in the tree, such as that of a running worker, refuses the move before anything changes. Only the leadership of the controllers ends for it. The whole tree is copied before the environment leaves its former store in one write, so an interruption leaves either a working environment there or one that repeating the move completes. `state share` seals the same tree for its new readers, and running controllers take up their leadership again afterwards.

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
- Claims on the record of a run let one worker advance the run. Clients can follow events or request cancellation independently
- Resource claims coordinate changes to the environment across runs and direct commands

Workers buffer progress before appending events to the run. A worker can die after a change takes effect and before its event reaches state. [Resuming](design/releases.md#03-interruption) continues the event sequence and uses recorded requests, receipts and live observations to recover work. Workers reopen the retained definition with the current state store and its credential sources. Without a saved plan, the retained definition can replace a newer release.

[GitHub delivery](design/releases.md#06-delivery) uses `code-hosts` to check out a commit and deploys in the delivery process. For whole-environment releases, production delivery and named runs retain the definition and source under the deployment claim before executing the graph. A direct library deployment can leave a release without those inputs.

When a worker loses its claim, the leader can take over the pending run. It can dispatch a new deployment even when the inputs from the last whole-environment release are missing. Periodic duties need those inputs to dispatch due commands, inspect drift, attempt repairs, evaluate queue and backup alerts and maintain machines.

Services on each host run [liveness probes](design/processes.md#051-supervisor), outbox relays, backups and a monitor that collects telemetry and delivers alerts, independently of the leader. Controller enrollment updates the environment monitor's [heartbeat requirements](design/observability.md#044-heartbeats).

For [scheduled and requested containers](design/processes.md#041-scheduled_and_requested_runs), a host worker records the container ID before dispatch and saves the outcome and available output for the workload journal. During [maintenance](design/machines.md#031-upkeep), systemd keeps the result of each package command on the machine until maintenance has read it.

## [04]-[LIBRARIES]

Each library has its own API and Cargo features. Packages use `zirbana-<name>`, with `zirbana` for the project model and `zirbana-cli` for the executable.

Rust callers choose supplier features per library and can enroll mesh peers or order hosted Valkey servers directly. [Designs](design/) distinguish library operations from deployment support.

- Definitions · [Project model][project] · [Declarations in Rust][declarations] · [Builders][bindings] · [Test fixtures][fixtures]
- Definitions in apps · [App access][configuration] · [Connection types][resources]
- Infrastructure · [Deployment][] · [Placement][] · [Rollouts][rollouts] · [Provisioning][] · [State][] · [MCP][] · [Code hosts][code-hosts]
- Cloud · [Accounts][accounts] · [Compute][compute] · [Costs][costs]
- Containers · [Builds][build] · [Registries][registry] · [Docker][docker] · [Kubernetes][kubernetes] · [K3s][k3s]
- Databases · [PostgreSQL][postgres] · [Valkey][valkey] · [Managed databases][managed-databases]
- Storage · [Object storage][object-storage] · [Volumes][volumes] · [Backups][backup]
- Networks · [Reachability][] · [Virtual networks][virtual] · [Mesh networks][mesh]
- Entrances · [DNS][] · [Certificates][] · [Reverse proxy][proxy] · [Edge services][edge]
- Hosts · [Machines][machine] · [SSH][] · [Services][service] · [Firewall][] · [Updates][maintenance] · [Lima][]
- Programs on a host · [Leases][] · [Files][] · [Terminal][]
- Messaging · [Queues, workflows and streams][jobs]
- Observability · [Telemetry][telemetry] · [Monitoring][monitoring]

[project]: ../crates/definition/project/README.md
[declarations]: ../crates/definition/declarations/README.md
[bindings]: ../crates/definition/bindings/README.md
[configuration]: ../crates/definition/configuration/README.md
[resources]: ../crates/definition/resources/README.md
[fixtures]: ../crates/definition/fixtures/README.md
[deployment]: ../crates/infrastructure/deployment/README.md
[placement]: ../crates/infrastructure/placement/README.md
[rollouts]: ../crates/infrastructure/rollouts/README.md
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
[kubernetes]: ../crates/containers/kubernetes/README.md
[k3s]: ../crates/containers/k3s/README.md
[postgres]: ../crates/databases/postgres/README.md
[valkey]: ../crates/databases/valkey/README.md
[managed-databases]: ../crates/databases/managed-databases/README.md
[object-storage]: ../crates/storage/object-storage/README.md
[volumes]: ../crates/storage/volumes/README.md
[backup]: ../crates/storage/backup/README.md
[reachability]: ../crates/networking/reachability/README.md
[virtual]: ../crates/networking/virtual-networks/README.md
[mesh]: ../crates/networking/mesh-networks/README.md
[dns]: ../crates/networking/dns/README.md
[certificates]: ../crates/networking/certificates/README.md
[proxy]: ../crates/networking/reverse-proxy/README.md
[edge]: ../crates/networking/edge/README.md
[machine]: ../crates/hosts/machine/README.md
[ssh]: ../crates/hosts/ssh/README.md
[service]: ../crates/hosts/service-manager/README.md
[firewall]: ../crates/hosts/firewall/README.md
[maintenance]: ../crates/hosts/maintenance/README.md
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

Linux x64 runners build every executable, as compiling `zirbana-deployment` takes about 21 GB and GitHub's macOS runner has 7 GB. Zig compiles the C libraries and links. Apple licenses its SDK for its own computers only, so the `engine` shell of the [flake](../flake.nix) holds stubs that name Apple's frameworks, and macOS looks up their functions when the engine starts. If a dependency needs another framework, linking fails with its name, which then belongs in that list.

[Remote installation](../cli/README.md#016-installation) uses a matching static Linux executable, staged assets or a release download. `ZIRBANA_ENGINE_ASSETS` can point to the bundle's `engines` directory with its `SHA256SUMS`.

`controller update` stages Linux builds for the enrolled architectures in shared state. Each controller fetches the builds by digest and starts its new executable once beside the running one. If that succeeds, it activates the executable and the updated definition together and restarts. Moving state requires [enrolling controllers again](../crates/infrastructure/deployment/README.md#013-controllers).
