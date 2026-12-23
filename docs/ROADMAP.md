# [ROADMAP]

Unfinished work, by phase. Each row names the outcome, the package or folder holding it and the behavior that finishes it. The commit finishing a row deletes it.

Rows are finished when they run on a real system through create, change, interruption, recovery and removal. Foundation precedes production, and both precede the rest. Rows of the last four phases run side by side.

Paths opening with `deployment` sit under `crates/infrastructure`.

## [01]-[CORRECTIONS]

Wrong behavior of present code. Rows need no other row and precede new capability in their package.

| [INDEX] | [BEHAVIOR]                                                                      | [HOME]                                      | [CORRECT_BEHAVIOR]                                         |
| :-----: | :------------------------------------------------------------------------------ | :------------------------------------------ | :--------------------------------------------------------- |
|  [01]   | Pruning reads a Docker label as a path and removes objects outside its sessions | `deployment/development`                    | Labels are validated, and stale sockets are removed        |
|  [02]   | Requests recorded and never sent stay pending forever                           | `deployment/machines`                       | Send again, look up or stop by the provider's guarantee    |
|  [03]   | Routes load before their DNS records exist, and the first certificate fails     | `deployment/routes`                         | Records are confirmed before a certificate is requested    |
|  [04]   | Backup timers run on the computer that applied                                  | `deployment/backups`                        | Timers run where the data is                               |
|  [05]   | Proxy administration answers every container on its network                     | `networking/reverse-proxy`                  | Administration answers the engine alone                    |
|  [06]   | Connections open at the drain deadline fail a release that already switched     | `networking/reverse-proxy`                  | Remaining connections close and the release finishes       |
|  [07]   | Networks, disks, addresses, tunnels and databases outlive their declaration     | `deployment/retirement`                     | Plans remove them or name what is kept                     |
|  [08]   | Created networks lack a gateway on AWS and an ingress rule on Google Cloud      | `networking/virtual-networks`               | Created machines are reachable                             |
|  [09]   | Schema changes wait for locks without limit inside a five-minute deadline       | `databases/postgres`                        | Lock waits are bounded and index builds are not            |
|  [10]   | Locked buckets on SeaweedFS permit an overwrite                                 | `storage/object-storage`                    | Overwrites are refused and versions kept                   |
|  [11]   | Release identity digests report text                                            | `deployment/releases`                       | Identity digests the resolved model                        |
|  [12]   | Checkouts of one project share containers and databases                         | `deployment/development`                    | Each checkout has its own                                  |
|  [13]   | Units with a probe name a versioned engine path and restart at each upgrade     | `hosts/service-manager`                     | Unit files change when the service changes                 |
|  [14]   | SSH from the engine has no timeout, agent, certificate or jump host             | `deployment/machines`                       | Every option of `hosts/ssh` is reachable from a machine    |
|  [15]   | Database sessions idle in a transaction end after a fixed minute                | `databases/postgres`                        | Limit is a field with a stated default                     |
|  [16]   | Pinned Traefik and Zitadel images have published advisories                     | `deployment/services`                       | Pins with a published advisory are replaced                |
|  [17]   | Metric names and units differ from OpenTelemetry's conventions                  | `hosts/machine`                             | Published dashboards and alert rules read them             |
|  [18]   | Hosted PostgreSQL applies roles and databases with no plan or removal           | `databases/postgres`                        | Hosted servers take the plan self-hosted ones take         |
|  [19]   | Connection reserve and temporary file share are fixed                           | `databases/postgres`                        | Both are fields with a stated default                      |
|  [20]   | One send wakes every worker of every queue, and the relay polls                 | `messaging/jobs`                            | Sends wake the workers and relay of their queue            |
|  [21]   | Traces stop at a queue                                                          | `messaging/jobs`                            | Jobs hold the `traceparent` of their send                  |
|  [22]   | Schedules enqueue the newest missed time alone                                  | `messaging/jobs`                            | Catch-up is a field: every missed time, the newest or none |
|  [23]   | Telemetry queries decode every batch and hold every duration in memory          | `observability/telemetry`                   | Queries read columns, and durations are histograms         |
|  [24]   | Partition size and message limits are fixed                                     | `messaging/jobs`, `observability/telemetry` | Each is a field with a stated default                      |
|  [25]   | Containers with a lifetime of zero are accepted                                 | `containers/docker`                         | Zero is refused                                            |
|  [26]   | Python project names holding a NUL reach a build                                | `containers/build`                          | Names are refused with their file                          |

## [02]-[FOUNDATION]

Every provider and service added before this phase is written twice.

| [INDEX] | [WORK]                                                                    | [HOME]                                              | [FINISHED_WHEN]                                                                 |
| :-----: | :------------------------------------------------------------------------ | :-------------------------------------------------- | :------------------------------------------------------------------------------ |
|  [01]   | `Resource` contract, convergence, recovery and removal                    | `infrastructure/provisioning`                       | Killing a client between intent and request leaves one resource on the next run |
|  [02]   | Every provider resource on that contract                                  | `cloud`, `networking`, `databases`                  | No provider name appears in `deployment`                                        |
|  [03]   | Operation graph shared by plan and apply, saved plans, partial apply      | `deployment/planning`, `deployment/execution`       | Saved plans applied elsewhere perform the listed operations                     |
|  [04]   | Records per address, shared and exclusive claims, expiry and generation   | `infrastructure/state`                              | Separate apps deploy at once and a displaced controller cannot act              |
|  [05]   | `Service` contract with one file per category                             | `deployment/services`                               | New suppliers add one module and edit no match                                  |
|  [06]   | Definition in the finished [shape](SHAPE.md)                              | `definition/project`, `definition/bindings`         | Moving a database to a provider changes one value                               |
|  [07]   | Raw provider resources and `properties`                                   | `cloud/accounts`, `definition/project`              | Resources outside the catalog have plan, ownership, drift and removal           |
|  [08]   | One container replacement, native health checks, `Control.Session` builds | `containers/docker`, `containers/build`             | Services, processes and proxies share one recovery                              |
|  [09]   | Library packages free of the definition model, typed failures             | Capability packages                                 | Outside projects compile each package with plain inputs                         |
|  [10]   | One request type per operation for commands, MCP and automation clients   | `deployment`, `infrastructure/mcp`, `cli`           | Operations are declared once and reachable from each                            |
|  [11]   | `aliases`, `protect`, `adopt` and `existing` on every kind                | `infrastructure/provisioning`, `definition/project` | Renaming a database changes records alone                                       |

## [03]-[PRODUCTION]

Outside companies install Zirbana and run a public app with recovery and delivery.

| [INDEX] | [WORK]                                                                     | [HOME]                                             | [FINISHED_WHEN]                                                       |
| :-----: | :------------------------------------------------------------------------- | :------------------------------------------------- | :-------------------------------------------------------------------- |
|  [01]   | Released engine, npm, PyPI, NuGet and crates.io packages, `init`           | `sdks`, `cli`, `.github/workflows`                 | One command installs it on each platform                              |
|  [02]   | Controller and machine agent                                               | `deployment/controller`, `deployment/agent`        | Closing the client changes nothing that runs                          |
|  [03]   | Certificates ordered by the engine through DNS, renewed by the controller  | `networking/certificates`                          | New hostnames answer over TLS on the first apply, on every proxy      |
|  [04]   | Firewall rules, gateways and interfaces derived from routes and access     | `networking/virtual-networks`, `hosts/machine`     | Machines created on each provider are reachable with no console       |
|  [05]   | WAL archive and physical backup on the data's host, restore into service   | `databases/postgres`, `storage/backup`             | Databases return to a chosen second and the app continues             |
|  [06]   | Safe schema apply: lock limits, hazards per change, renames, backfills     | `databases/postgres/schema`                        | Blocked changes yield to traffic, and hosted databases take a schema  |
|  [07]   | Shared proxy per machine, more than one public machine, health, drain      | `networking/reverse-proxy`, `deployment/routes`    | Losing a machine loses no route                                       |
|  [08]   | Rolling, weighted, blue-green releases with analysis, promotion            | `deployment/releases`                              | One artifact set advances between environments and returns on failure |
|  [09]   | Rollback across release tasks and compatible schemas                       | `deployment/releases`                              | Older releases serve again, or the plan names what blocks them        |
|  [10]   | Pipelines with a pinned engine, workload identity, status and previews     | `infrastructure/code-hosts`, `deployment/previews` | Merges deliver from a clean runner on GitHub, GitLab and Forgejo      |
|  [11]   | Telemetry, dashboards, objectives and alerts with the first machine        | `observability/{telemetry,monitoring}`             | Failures reach a person with no client running                        |
|  [12]   | Encrypted secret store, cloud secret managers, rotation                    | `security/secret-stores`                           | Rotating a credential interrupts no app                               |
|  [13]   | Drift per field, import, inventory, cost per operation, policy             | `deployment/planning`, `cloud/costs`               | Existing accounts become a definition with an empty plan              |
|  [14]   | Local session: per-process start, file sync, checkout identity, dashboard  | `deployment/development`                           | Checkouts run side by side and an edit restarts one process           |
|  [15]   | Reachable buckets: public, signed and browser uploads, real object lock    | `storage/object-storage`, `deployment/routes`      | Browsers upload files and a locked object survives an overwrite       |
|  [16]   | Scheduled tasks on every compute supplier, daemon schedules                | `deployment/releases`, `hosts/service-manager`     | Each due time runs once and its result is recorded                    |
|  [17]   | Hung replicas leave traffic and restart                                    | `deployment/agent`, `containers/docker`            | Requests avoid a hung replica within its probe interval               |
|  [18]   | Hosted registries, promotion by digest, retention, missing layers over SSH | `containers/registry`                              | Machines receive the layers they lack and no others                   |
|  [19]   | Builders per platform, hosted builders, remote build caches                | `containers/build`                                 | Clean runners reuse the last build of each platform                   |
|  [20]   | Limits, order and restart counts under launchd                             | `hosts/service-manager`                            | Daemons behave alike on macOS and Linux                               |
|  [21]   | State moved between stores, readers added and removed                      | `infrastructure/state`                             | Former readers open no later record                                   |
|  [22]   | Verified restores on a schedule, destinations with retention locks         | `storage/backup`, `deployment/controller`          | Unrestorable backups raise an alert before they are needed            |
|  [23]   | Zones created, delegated and moved, RFC 2136 servers                       | `networking/dns`                                   | Domains move between DNS suppliers with no failed lookup              |
|  [24]   | Public gateway for machines with no public address                         | `networking/reverse-proxy`, `deployment/routes`    | Machines behind NAT serve a public route                              |

## [04]-[LANGUAGES]

| [INDEX] | [WORK]                                                           | [HOME]                                     | [FINISHED_WHEN]                                           |
| :-----: | :--------------------------------------------------------------- | :----------------------------------------- | :-------------------------------------------------------- |
|  [01]   | Worker libraries in TypeScript, Python and C# over the Rust core | `messaging/jobs`, `sdks/<language>/worker` | Jobs commit with the app's transaction in each language   |
|  [02]   | Definitions in C# and Rust                                       | `definition/bindings`, `sdks/dotnet`       | Four languages print one document with source positions   |
|  [03]   | Fixtures for every resource kind in four languages               | `deployment/development`, `sdks`           | Tests take an isolated bucket, cache or queue in one line |
|  [04]   | Typed automation clients                                         | `sdks`                                     | Programs plan and apply with typed results                |
|  [05]   | Concurrency and rate per key, priority, batches, child workflows | `messaging/jobs`                           | One customer's backlog delays no other customer           |
|  [06]   | Remaining package managers: npm, Yarn, Bun, pip, Poetry          | `containers/build/ecosystems`              | Projects build from their own lockfile                    |

## [05]-[PROVIDERS_AND_DATA]

| [INDEX] | [WORK]                                                                      | [HOME]                                            | [FINISHED_WHEN]                                                      |
| :-----: | :-------------------------------------------------------------------------- | :------------------------------------------------ | :------------------------------------------------------------------- |
|  [01]   | Hosted PostgreSQL on AWS, Google Cloud, Azure, DigitalOcean, Neon, Supabase | `databases/managed-databases`                     | Schema, extensions, roles, settings and queues work on each          |
|  [02]   | Hosted caches and key-value stores                                          | `databases/managed-databases`, `databases/valkey` | Caches move to a provider with one value                             |
|  [03]   | Buckets on S3, R2, Google Cloud Storage, Azure Blob, Spaces, B2             | `storage/object-storage`                          | Contents, keys and metadata survive a move                           |
|  [04]   | Moves between machines, versions and suppliers                              | `deployment/services/transfers`                   | Plans state the last reversible point and the cutover loses no write |
|  [05]   | Standbys, failover, read routing, logical replication, change capture       | `databases/postgres/replication`                  | Losing the primary loses no acknowledged commit                      |
|  [06]   | Major upgrades, repacking, reindexing, partition retention                  | `databases/postgres/{upgrades,maintenance}`       | Upgrades follow a tested restore and return on failure               |
|  [07]   | Persistence, replication, cluster and backup of Valkey                      | `databases/valkey`                                | Lost servers return with their keys                                  |
|  [08]   | Analytical database, ingestion, rollups, exports                            | `databases/clickhouse`                            | Streams land once in a declared table                                |
|  [09]   | Text and vector search with rebuild and swap                                | `databases/search`                                | Indexes rebuild with no failed query                                 |
|  [10]   | Machines, disks and networks on OVHcloud, Scaleway, Vultr, Linode           | `cloud/compute`, `networking/virtual-networks`    | Each passes the contract AWS passes                                  |
|  [11]   | Clients generated from provider specifications                              | `cloud/accounts`                                  | No request or response type is written by hand                       |
|  [12]   | Mesh enrollment, plain WireGuard, private names, fixed egress               | `networking/mesh-networks`, `deployment/networks` | Services keep their names across machines and providers              |
|  [13]   | Load balancers, CDN, tunnels and signed playback across providers           | `networking/edge`, `networking/virtual-networks`  | Changing the edge supplier fails no request                          |
|  [14]   | S3 interface over Google Cloud Storage and Azure Blob                       | `storage/object-storage`                          | App code keeps its S3 client on every supplier                       |
|  [15]   | Queues on SQS, Pub/Sub, Service Bus, Cloudflare Queues and NATS             | `messaging/jobs`, `messaging/brokers`             | Sends still commit with app data                                     |
|  [16]   | Streams on NATS, Kafka, Kinesis and Event Hubs, ordered per key             | `messaging/brokers`                               | Consumers scale with replicas and keep order per key                 |
|  [17]   | Hosted ClickHouse, OpenSearch, Meilisearch and Qdrant                       | `databases/managed-databases`                     | Each serves the request its self-hosted form serves                  |
|  [18]   | Time series tables with retention and rollups                               | `databases/clickhouse`, `databases/postgres`      | Late and repeated points land once                                   |
|  [19]   | Hosted telemetry, outside probes, status page                               | `observability/telemetry`                         | Changing the supplier loses no alert                                 |
|  [20]   | Embedded databases on durable volumes                                       | `deployment/services`, `storage/backup`           | SQLite files restore to a chosen backup                              |
|  [21]   | Backup and restore of every store                                           | `storage/backup`                                  | Each stateful kind has a verified restore                            |
|  [22]   | Private endpoints, peering across accounts                                  | `networking/virtual-networks`                     | Hosted databases answer on a private address                         |
|  [23]   | Prepaid machines: renewal, cancellation, end of term                        | `cloud/compute`                                   | Plans state the term and no machine renews by surprise               |

## [06]-[COMPANY_SERVICES]

| [INDEX] | [WORK]                                                                    | [HOME]                                            | [FINISHED_WHEN]                                                 |
| :-----: | :------------------------------------------------------------------------ | :------------------------------------------------ | :-------------------------------------------------------------- |
|  [01]   | Event gateway: verified events in, signed webhooks out, replay            | `messaging/webhooks`                              | Repeated and missed events reach the app once                   |
|  [02]   | Mail with domain records, suppression and events. SMS and push            | `messaging/notifications`                         | Sends commit with app data and report their delivery            |
|  [03]   | Payment events, meters and catalog                                        | `messaging/webhooks`, `cloud/accounts`            | Billing agrees with recorded usage after a restore              |
|  [04]   | Directory with SSO, SCIM, organizations, machine and device identity      | `security/identity`                               | Tenants connect their identity provider with no app change      |
|  [05]   | Relationship store and model rollout                                      | `security/authorization`                          | Model changes that strand a relation are refused                |
|  [06]   | API keys, limits and metering beside every proxy                          | `security/api-keys`                               | Revoked keys fail on every machine within a stated bound        |
|  [07]   | Route limits, WAF, bans, image scanning and signatures                    | `networking/reverse-proxy`, `containers/registry` | Flagged images never start and abusive clients are refused      |
|  [08]   | Audit of operators, directory and apps                                    | `deployment/access`, `storage/object-storage`     | Every access and change has an actor and cannot be altered      |
|  [09]   | Model routing, budgets and self-hosted serving                            | `networking/model-gateway`                        | Failing providers fall back within their budget                 |
|  [10]   | Feature flags served over OpenFeature                                     | `deployment/services`                             | Flags change with no release                                    |
|  [11]   | Operator grants from a company directory, expiring, over SSH certificates | `security/identity`, `hosts/ssh`                  | Leaving the directory ends access everywhere                    |
|  [12]   | Private certificate authority, partner client certificates                | `networking/certificates`, `security/identity`    | Partners call a route with a certificate and others are refused |
|  [13]   | Moves between directories, mail suppliers and secret stores               | `deployment/services/transfers`                   | Users, suppression lists and secrets survive the move           |
|  [14]   | Hosted flag, API key and payment suppliers                                | `deployment/services`, `security/api-keys`        | Each serves the request its self-hosted form serves             |

## [07]-[SCALE]

| [INDEX] | [WORK]                                                           | [HOME]                                            | [FINISHED_WHEN]                                               |
| :-----: | :--------------------------------------------------------------- | :------------------------------------------------ | :------------------------------------------------------------ |
|  [01]   | Workloads on Kubernetes, K3s installed over SSH, hosted clusters | `containers/kubernetes`, `containers/k3s`         | Environments move from Docker to a cluster with one value     |
|  [02]   | Hosted compute: Fargate, Cloud Run, Container Apps, App Platform | `cloud/compute`                                   | Apps run with no machine declared                             |
|  [03]   | Autoscaling of replicas and machines, wake on request            | `infrastructure/placement`, `deployment/machines` | Spikes add capacity and their end removes it                  |
|  [04]   | Regions, replicas, routing, cells and residency                  | `deployment/regions`                              | Lost regions are evacuated and data stays in its jurisdiction |
|  [05]   | GPU drivers, partitioning, handover and quotas                   | `hosts/machine`, `infrastructure/placement`       | Workloads share a device within declared limits               |
|  [06]   | Sandboxes for untrusted code with pause and pools                | `containers/sandboxes`                            | Hostile code reaches neither host nor network                 |
|  [07]   | MQTT, device certificates, staged updates                        | `messaging/brokers`, `security/identity`          | Failed updates stop their rollout                             |
|  [08]   | Transcoding, renditions and cost per output                      | `messaging/jobs`, `networking/edge`               | Rendition costs are attributed to their upload                |
|  [09]   | Host patching, evacuation and planned reboots                    | `hosts/machine`, `deployment/machines`            | Fleets are patched with every service answering               |
|  [10]   | Controller for environments with no machine                      | `deployment/controller`                           | Backups and renewal run on hosted compute                     |
|  [11]   | Existing Kubernetes clusters used and adopted                    | `containers/kubernetes`                           | Objects of other owners stay unchanged                        |
