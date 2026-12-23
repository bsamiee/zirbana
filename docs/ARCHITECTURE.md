# [ARCHITECTURE]

One Rust engine reads the definition, compares it with real systems and drives the system owning each effect. Capabilities live in packages usable without the engine.

## [01]-[ROLES]

One binary runs in these roles:

| [INDEX] | [ROLE]        | [RUNS_ON]                                       | [OWNS]                                                                       |
| :-----: | :------------ | :---------------------------------------------- | :--------------------------------------------------------------------------- |
|  [01]   | Client        | Laptop, CI job, agent                           | Evaluating the definition, building, planning, showing results               |
|  [02]   | Controller    | One machine or hosted process of an environment | Applying plans, schedules, drift, renewal, alerts, previews, provider events |
|  [03]   | Machine agent | Every machine of an environment                 | Containers, probes, proxy routes, telemetry queue, local backups             |

Clients perform every role for an environment with no controller. Work that must continue after a client exits (backups, certificate renewal, probes, alerts) belongs to the controller or the machine holding the data.

## [02]-[OPERATION_GRAPH]

```mermaid
flowchart LR
    definition["Definition"] --> resolution["Resolution"]
    evidence["Observed systems"] --> planning["Planning"]
    records["Recorded state"] --> planning
    resolution --> planning
    planning --> plan["Plan: operations and edges"]
    plan --> execution["Execution"]
    execution --> records
```

1. Language hosts evaluate the definition into one document with source positions
2. Resolution turns the document and an environment into resources, services, workloads and routes, each with one address
3. Planning reads recorded state and live systems in bulk and asks each owner for the difference
4. Plans are arrays of operations. Each holds its target, cause, inputs, dependencies, interruption, data effect, cost and the evidence it relies on
5. Execution starts operations with finished dependencies, limited by each account's or host's quota. A failure stops its dependents alone
6. Each effect records its intent, the owner's receipt and the outcome, and any controller can resume it

Plan and apply share one `Operation` type for local work, named environments, rollback, promotion, previews, moves and removal. An input produced by another operation names that operation and field.

## [03]-[CONTRACTS]

### [03.1]-[RESOURCE]

`Resource` in `infrastructure/provisioning` is the lifecycle of anything a provider or host owns:

| [INDEX] | [OPERATION]                   | [RULE]                                                                                     |
| :-----: | :---------------------------- | :----------------------------------------------------------------------------------------- |
|  [01]   | Read, list                    | Return identity, owner, revision, readiness and dependents. Absent differs from unreadable |
|  [02]   | Difference                    | Name changed fields and whether each updates or replaces                                   |
|  [03]   | Create, update, adopt, delete | Return a receipt. The owner's mark and the request identity are sent with the call         |
|  [04]   | Status                        | Resume a receipt after a lost reply                                                        |
|  [05]   | Guarantee                     | State what a repeated request does: idempotency token, unique name, readable mark, nothing |

One convergence loop, one recovery and one removal order serve every resource kind. Providers implement the contract in their module and register it once.

### [03.2]-[SERVICE]

`Service` in `infrastructure/deployment` is a category's supplier: observe, plan, apply, connect, back up, restore, move and remove. PostgreSQL on a machine and RDS implement the same contract. A supplier declares the options it lacks, and planning refuses them before any effect.

### [03.3]-[STATE]

- Records are stored per address and committed by one conditional write of a small head object per unit
- Claims are exclusive for changed addresses and shared for dependencies, expire unless renewed, and carry a generation hosts enforce
- Journal entries are separate objects. Checkpoints drop settled entries older than the retained releases
- Records and saved plans are sealed to operators, CI and key services. Secrets are references in both
- Local files, S3-compatible stores, Google Cloud Storage, Azure Blob and PostgreSQL implement one store

## [04]-[PACKAGES]

Packages sit at `crates/<category>/<package>` and publish as `zirbana-<package>`. Each package is a product someone installs alone. Categories are fields holding more than one product, and carry no manifest or code.

| [INDEX] | [CATEGORY]       | [PACKAGE]           | [OWNS]                                                                       |
| :-----: | :--------------- | :------------------ | :--------------------------------------------------------------------------- |
|  [01]   | `definition`     | `project`           | Definition model, checks, JSON Schema. Rust SDK published as `zirbana`       |
|  [02]   | `definition`     | `bindings`          | Builders in other languages from the schema                                  |
|  [03]   | `definition`     | `configuration`     | Typed access to an app's variables, written where its compiler reads it      |
|  [04]   | `infrastructure` | `deployment`        | Resolution, planning, execution, releases, recovery, sessions                |
|  [05]   | `infrastructure` | `placement`         | Assignment of workloads to hosts under capacity, quota and spread            |
|  [06]   | `infrastructure` | `state`             | Locked, versioned, sealed records over files and object stores               |
|  [07]   | `infrastructure` | `mcp`               | Engine operations as agent tools and resources                               |
|  [08]   | `cloud`          | `accounts`          | Authenticated clients and operation polling shared by provider modules       |
|  [09]   | `cloud`          | `compute`           | Machines, disks, images, addresses, offers and quotas                        |
|  [10]   | `cloud`          | `costs`             | Prices and charges                                                           |
|  [11]   | `networking`     | `dns`               | Zones, records, delegation and propagation                                   |
|  [12]   | `networking`     | `virtual-networks`  | Networks, routes, peering, NAT, firewalls, load balancers                    |
|  [13]   | `networking`     | `mesh-networks`     | Peers, enrollment, routes and policy of WireGuard meshes                     |
|  [14]   | `networking`     | `reverse-proxy`     | Routes, publication, drain and certificates a proxy serves                   |
|  [15]   | `networking`     | `edge`              | CDN, cache rules, tunnels and signed access                                  |
|  [16]   | `databases`      | `postgres`          | Roles, schema, extensions, settings, pooler, statistics, backup, replication |
|  [17]   | `databases`      | `valkey`            | Users, persistence, replication, statistics                                  |
|  [18]   | `databases`      | `managed-databases` | Hosted servers, pools, replicas and offers                                   |
|  [19]   | `storage`        | `object-storage`    | Buckets, access, lifecycle and transfers on any store                        |
|  [20]   | `storage`        | `backup`            | Archives, retention, verification and copies                                 |
|  [21]   | `messaging`      | `jobs`              | Queues, streams, schedules and workflows                                     |
|  [22]   | `observability`  | `telemetry`         | Signals, export, receipt, storage and queries                                |
|  [23]   | `observability`  | `monitoring`        | Probes, objectives, alerts, dashboards and status pages                      |
|  [24]   | `security`       | `secret-stores`     | Read, write and rotate secrets in a store                                    |
|  [25]   | `containers`     | `docker`            | Docker Engine client planning and applying containers, networks and images   |
|  [26]   | `containers`     | `registry`          | References, platforms, manifests, credentials, layouts and signatures        |
|  [27]   | `containers`     | `build`             | Application source to image through BuildKit                                 |
|  [28]   | `hosts`          | `machine`           | Facts, commands, files and preparation of a host, local or over SSH          |
|  [29]   | `hosts`          | `ssh`               | Connections, commands, subsystems, forwarding                                |
|  [30]   | `hosts`          | `service-manager`   | Services and timers under systemd and launchd                                |
|  [31]   | `hosts`          | `terminal`          | Streams, raw mode, pseudoterminals, processes                                |
|  [32]   | `hosts`          | `filesystem`        | Atomic replacement, locks, verified downloads, caches                        |
|  [33]   | `hosts`          | `leases`            | Resources held by connections or for a time, cleaned after the last holder   |
|  [34]   | `hosts`          | `lima`              | Linux virtual machine on a Mac                                               |

Packages arriving with roadmap work, created with their first working operation:

| [INDEX] | [PATH]                                                             | [OWNS]                                                         |
| :-----: | :----------------------------------------------------------------- | :------------------------------------------------------------- |
|  [01]   | `infrastructure/provisioning`                                      | Resource contract, graph, convergence, recovery and removal    |
|  [02]   | `infrastructure/code-hosts`                                        | Commits, change requests, status and pipelines of code hosts   |
|  [03]   | `networking/certificates`                                          | ACME orders, renewal, provider-managed certificates            |
|  [04]   | `databases/clickhouse`, `databases/search`                         | Analytical database, text and vector indexes                   |
|  [05]   | `messaging/brokers`                                                | MQTT, NATS and Kafka topics, access and consumers              |
|  [06]   | `messaging/webhooks`, `messaging/notifications`                    | Signed events in and out. Mail, SMS and push                   |
|  [07]   | `security/identity`, `security/authorization`, `security/api-keys` | Directories, relationship stores, customer keys and metering   |
|  [08]   | `containers/kubernetes`, `containers/k3s`, `containers/sandboxes`  | Workloads on any cluster, K3s installation, isolated execution |
|  [09]   | `networking/model-gateway`                                         | Model routing, budgets and serving                             |

`cli/` holds the binary, `sdks/<language>/` the published language packages, `xtask/` repository maintenance, `tests/crates/<category>/<package>` the suites and `images/` the container images built here. The workspace root holds no package.

## [05]-[DEPENDENCIES]

Arrows point from a category to those that depend on it:

```mermaid
flowchart BT
    observability --> hosts
    observability --> databases
    hosts --> containers
    cloud --> networking
    cloud --> databases
    cloud --> storage
    cloud --> security
    project["definition/project"] --> placement["infrastructure/placement"]
    project --> state["infrastructure/state"]
    placement --> deployment
    state --> deployment
    containers --> deployment
    networking --> deployment
    databases --> deployment
    storage --> deployment
    security --> deployment
    messaging --> deployment
    deployment --> mcp
    mcp --> cli
```

- Capability packages take plain values and never read the definition. The engine converts
- `definition/project` depends on no other package. `bindings`, `configuration`, `placement`, `state`, `deployment`, `mcp`, `cli` and `xtask` read it
- `infrastructure/provisioning` arrives below `cloud`, `networking`, `databases` and `storage`
- Provider SDKs sit behind one feature per provider in the package of their field. Clients shared by more than one field sit in `cloud/accounts`
- Provider clients come from the provider's maintained SDK, else are generated from its published specification
- Exit statuses, messages and next steps are rendered in `cli/`. Libraries return typed failures
- Services Zirbana runs of its own are roles of the engine binary over their packages: event gateway, API key authorization, outbox relay, S3 gateway
