# [ROADMAP]

Unfinished work, by phase. Each row names the outcome, the package or folder holding it and the behavior that finishes it. The commit finishing a row deletes it.

Rows are finished when they run on a real system through create, change, interruption, recovery and removal. Phases 1 and 2 are ordered. Rows of later phases start once their named dependency exists.

## [01]-[FOUNDATION]

Every provider and service added before this phase is written twice.

| [INDEX] | [WORK]                                                                                        | [HOME]                                                  | [FINISHED_WHEN]                                                         |
| :-----: | :-------------------------------------------------------------------------------------------- | :------------------------------------------------------ | :---------------------------------------------------------------------- |
|  [01]   | `Resource` contract, convergence, recovery and removal                                        | `infrastructure/provisioning`                           | A client killed between intent and request finishes with one resource   |
|  [02]   | Machines, disks, addresses, networks, DNS, tunnels and databases on it                        | Provider modules of `cloud`, `networking`, `databases`  | No provider name appears in `deployment`                                |
|  [03]   | Operation graph shared by plan and apply, saved plans, partial apply                          | `deployment/planning`, `deployment/execution`           | Another machine applies a saved plan and performs the listed operations |
|  [04]   | Records per address, shared and exclusive claims, expiry and generation                       | `infrastructure/state`                                  | Two apps deploy at once and a displaced controller cannot act           |
|  [05]   | `Service` contract with one file per category                                                 | `deployment/services`                                   | A new supplier adds one module and edits no match                       |
|  [06]   | Definition in the [shape](SHAPE.md): `services`, references, `accounts`, `tasks`, `overrides` | `definition/project`, `definition/bindings`             | Moving a database to a provider changes one value                       |
|  [07]   | Raw provider resources and `properties`                                                       | `cloud/accounts`, `definition/project`                  | A resource outside the catalog has plan, ownership, drift and removal   |
|  [08]   | One container replacement, native health checks, `Control.Session` builds                     | `containers/docker`, `containers/build`                 | Services, processes and proxies share one recovery                      |
|  [09]   | Library packages free of the definition model, typed failures                                 | Every package outside `definition` and `infrastructure` | Each package compiles in an outside project with plain inputs           |
|  [10]   | One request type per operation for commands, MCP and automation clients                       | `deployment`, `infrastructure/mcp`, `cli`               | An operation is declared once and reachable from each                   |

## [02]-[PRODUCTION]

An outside company installs Zirbana and runs a public app with recovery and delivery.

| [INDEX] | [WORK]                                                                    | [HOME]                                          | [FINISHED_WHEN]                                                        |
| :-----: | :------------------------------------------------------------------------ | :---------------------------------------------- | :--------------------------------------------------------------------- |
|  [01]   | Released engine, npm, PyPI, NuGet and crates.io packages, `init`          | `packages`, `cli`, `.github/workflows`          | One command installs it on each platform                               |
|  [02]   | Controller and machine agent                                              | `deployment/controller`, `deployment/agent`     | Closing the client changes nothing that runs                           |
|  [03]   | Certificates ordered by the engine through DNS, renewed by the controller | `networking/certificates`                       | A new hostname answers over TLS on the first apply, on every proxy     |
|  [04]   | Firewall rules, gateways and interfaces derived from routes and access    | `networking/virtual-networks`, `hosts/machine`  | A machine created on each provider is reachable with no console        |
|  [05]   | WAL archive and physical backup on the data's host, restore into service  | `databases/postgres`, `storage/backup`          | A database returns to a chosen second and the app continues            |
|  [06]   | Safe schema apply: lock limits, hazards per change, renames, backfills    | `databases/postgres/schema`                     | A blocked change yields to traffic, and hosted databases take a schema |
|  [07]   | Shared proxy per machine, several public machines, health, drain          | `networking/reverse-proxy`, `deployment/routes` | Losing a machine loses no route                                        |
|  [08]   | Rolling, weighted, blue-green releases with analysis, promotion           | `deployment/releases`                           | One artifact set advances between environments and returns on failure  |
|  [09]   | Rollback across release tasks and compatible schemas                      | `deployment/releases`                           | An older release serves again, or the plan names what blocks it        |
|  [10]   | Pipelines with a pinned engine, workload identity, status and previews    | `delivery/code-hosts`, `deployment/previews`    | A merge delivers from a clean runner on GitHub, GitLab and Forgejo     |
|  [11]   | Telemetry, dashboards, objectives and alerts with the first machine       | `observability/telemetry`                       | A failure reaches a person with no client running                      |
|  [12]   | Encrypted secret store, cloud secret managers, rotation                   | `security/secret-stores`                        | Rotating a credential interrupts no app                                |
|  [13]   | Drift per field, import, inventory, cost per operation, policy            | `deployment/planning`, `cloud/costs`            | An existing account becomes a definition with an empty plan            |
|  [14]   | Local session: per-process start, file sync, checkout identity, dashboard | `deployment/development`                        | Two checkouts run side by side and an edit restarts one process        |
|  [15]   | Reachable buckets: public, signed and browser uploads, real object lock   | `storage/object-storage`, `deployment/routes`   | A browser uploads a file and a locked object survives an overwrite     |

## [03]-[LANGUAGES]

| [INDEX] | [WORK]                                                           | [HOME]                                          | [FINISHED_WHEN]                                             |
| :-----: | :--------------------------------------------------------------- | :---------------------------------------------- | :---------------------------------------------------------- |
|  [01]   | Worker libraries in TypeScript, Python and C# over the Rust core | `messaging/jobs`, `packages/<ecosystem>/worker` | A job commits with the app's transaction in each language   |
|  [02]   | Definitions in C# and Rust                                       | `definition/bindings`, `packages/dotnet`        | Four languages print one document with source positions     |
|  [03]   | Fixtures for every resource kind in four languages               | `deployment/development`, `packages`            | A test takes an isolated bucket, cache or queue in one line |
|  [04]   | Typed automation clients                                         | `packages`                                      | A program plans and applies with typed results              |
|  [05]   | Concurrency and rate per key, priority, batches, child workflows | `messaging/jobs`                                | One customer's backlog delays no other customer             |
|  [06]   | Remaining package managers: npm, Yarn, Bun, pip, Poetry          | `containers/build/ecosystems`                   | A project builds from its own lockfile                      |

## [04]-[PROVIDERS_AND_DATA]

| [INDEX] | [WORK]                                                                      | [HOME]                                            | [FINISHED_WHEN]                                                      |
| :-----: | :-------------------------------------------------------------------------- | :------------------------------------------------ | :------------------------------------------------------------------- |
|  [01]   | Hosted PostgreSQL on AWS, Google Cloud, Azure, DigitalOcean, Neon, Supabase | `databases/managed-databases`                     | Schema, extensions, roles, settings and queues work on each          |
|  [02]   | Hosted caches and key-value stores                                          | `databases/managed-databases`, `databases/valkey` | A cache moves to a provider with one value                           |
|  [03]   | Buckets on S3, R2, Google Cloud Storage, Azure Blob, Spaces, B2             | `storage/object-storage`                          | Contents, keys and metadata survive a move                           |
|  [04]   | Moves between machines, versions and suppliers                              | `deployment/services/transfers`                   | Plans state the last reversible point and the cutover loses no write |
|  [05]   | Standbys, failover, read routing, logical replication, change capture       | `databases/postgres/replication`                  | Losing the primary loses no acknowledged commit                      |
|  [06]   | Major upgrades, repacking, reindexing, partition retention                  | `databases/postgres/{upgrades,maintenance}`       | An upgrade follows a tested restore and returns on failure           |
|  [07]   | Persistence, replication, cluster and backup of Valkey                      | `databases/valkey`                                | A lost server returns with its keys                                  |
|  [08]   | Analytical database, ingestion, rollups, exports                            | `databases/clickhouse`                            | A stream lands once in a declared table                              |
|  [09]   | Text and vector search with rebuild and swap                                | `databases/search`                                | An index rebuilds with no failed query                               |
|  [10]   | Machines, disks and networks on OVHcloud, Scaleway, Vultr, Linode           | `cloud/compute`, `networking/virtual-networks`    | Each passes the contract AWS passes                                  |
|  [11]   | Clients generated from provider specifications                              | `cloud/accounts`                                  | No request or response type is written by hand                       |
|  [12]   | Mesh enrollment, plain WireGuard, private names, fixed egress               | `networking/mesh-networks`, `deployment/networks` | A service keeps its name across machines and providers               |
|  [13]   | Load balancers, CDN, tunnels, signed playback on several providers          | `networking/edge`, `networking/virtual-networks`  | Changing the edge supplier fails no request                          |

## [05]-[COMPANY_SERVICES]

| [INDEX] | [WORK]                                                               | [HOME]                                            | [FINISHED_WHEN]                                               |
| :-----: | :------------------------------------------------------------------- | :------------------------------------------------ | :------------------------------------------------------------ |
|  [01]   | Event gateway: verified events in, signed webhooks out, replay       | `messaging/webhooks`                              | A repeated or missed event reaches the app once               |
|  [02]   | Mail with domain records, suppression and events. SMS and push       | `messaging/notifications`                         | A send commits with app data and reports its delivery         |
|  [03]   | Payment events, meters and catalog                                   | `commerce/payments`                               | Billing agrees with recorded usage after a restore            |
|  [04]   | Directory with SSO, SCIM, organizations, machine and device identity | `security/identity`                               | A tenant connects its identity provider with no app change    |
|  [05]   | Relationship store and model rollout                                 | `security/authorization`                          | A model change that strands a relation is refused             |
|  [06]   | API keys, limits and metering beside every proxy                     | `security/api-keys`                               | A revoked key fails on every machine within a stated bound    |
|  [07]   | Route limits, WAF, bans, image scanning and signatures               | `networking/reverse-proxy`, `containers/registry` | A flagged image never starts and an abusive client is refused |
|  [08]   | Audit of operators, directory and apps                               | `deployment/access`, `storage/object-storage`     | Every access and change has an actor and cannot be altered    |
|  [09]   | Model routing, budgets and self-hosted serving                       | `ai/model-gateway`                                | A failing provider falls back within its budget               |
|  [10]   | Feature flags served over OpenFeature                                | `deployment/services`                             | A flag changes with no release                                |

## [06]-[SCALE]

| [INDEX] | [WORK]                                                           | [HOME]                                            | [FINISHED_WHEN]                                               |
| :-----: | :--------------------------------------------------------------- | :------------------------------------------------ | :------------------------------------------------------------ |
|  [01]   | Workloads on Kubernetes, K3s installed over SSH, hosted clusters | `containers/kubernetes`, `containers/k3s`         | An environment moves from Docker to a cluster with one value  |
|  [02]   | Hosted compute: Fargate, Cloud Run, Container Apps, App Platform | `cloud/compute`                                   | An app runs with no machine declared                          |
|  [03]   | Autoscaling of replicas and machines, wake on request            | `infrastructure/placement`, `deployment/machines` | A spike adds capacity and its end removes it                  |
|  [04]   | Regions, replicas, routing, cells and residency                  | `deployment/regions`                              | A lost region is evacuated and data stays in its jurisdiction |
|  [05]   | GPU drivers, partitioning, handover and quotas                   | `hosts/machine`, `infrastructure/placement`       | Two workloads share a device within declared limits           |
|  [06]   | Sandboxes for untrusted code with pause and pools                | `containers/sandboxes`                            | Hostile code reaches neither host nor network                 |
|  [07]   | MQTT, device certificates, staged updates                        | `messaging/brokers`, `security/identity`          | A failed update stops its rollout                             |
|  [08]   | Transcoding, renditions and cost per output                      | `messaging/jobs`, `networking/edge`               | A rendition's cost is attributed to its upload                |
|  [09]   | Host patching, evacuation and planned reboots                    | `hosts/machine`, `deployment/machines`            | A fleet is patched with every service answering               |
