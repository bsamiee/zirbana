# [BRIEF]

Zirbana is a software development kit for the whole backend and infrastructure of a company built from nothing, with an engine written in Rust. Its name is Persian زیربنا (zirbanā): substructure, infrastructure, literally under-building, and its repository and folder are lowercase `zirbana`.

## [01]-[PRODUCT]

Zirbana is the one tool a company built from nothing needs for its whole backend and infrastructure: machines, networks, stores, apps, background work, delivery, observation, and vendor integrations between them. It is a whole product built fresh, never a layer over other tools or a filler of gaps between them, and it runs none of their code.

Companies keep one definition in place of the tools and files they combine today:

| [INDEX] | [REPLACED]                | [TODAY]                                       | [IN_THE_DEFINITION]                                       |
| :-----: | :------------------------ | :-------------------------------------------- | :-------------------------------------------------------- |
|  [01]   | OpenTofu, Pulumi, Alchemy | Vendor resources in HCL or a program per tool | Vendor resources as values, each lifecycle held by engine |
|  [02]   | Aspire                    | App host program, deploy through another tool | Apps and their needs as rows, run and deployed by engine  |
|  [03]   | Kamal-style deployers     | Release commands over SSH, a file per app     | Releases as plan steps with gate, drain, and rollback     |
|  [04]   | Compose files             | Containers per host in YAML                   | Containers derived from rows                              |
|  [05]   | Service files             | Unit or property list per operating system    | One daemon value for both supervisors                     |
|  [06]   | Per-vendor consoles       | Settings entered by hand in each vendor's UI  | Values in code, under review and history                  |
|  [07]   | Build and telemetry files | Build files, collector YAML, dashboard JSON   | Derived from what the definition declares                 |

Projects import Zirbana in their own language and declare machines, containers, backend parts (a database, object storage, a cache, an analytical store, a reverse proxy, a telemetry pipeline), apps, daemons, and background work as short values in code. Every service a company needs is declarable and integrated, configured by its values, with each shape refined. Its engine makes real systems match what a project declares and keeps them matched, from one machine to a cluster and from self-hosted to hosted, with no code moved.

Consumers state what they want, and Zirbana holds everything else: correct settings for each part, differences between one computer and another, how an app becomes an image, how a thing starts and stays running, how a change reaches a real system, and how a part upgrades without losing its data.

Published pieces form one product:

| [INDEX] | [PIECE]           | [IS]                                                   | [CONSUMER_SEES]                                             |
| :-----: | :---------------- | :----------------------------------------------------- | :---------------------------------------------------------- |
|  [01]   | Engine            | One program holding every piece of logic, with a CLI   | Binary its declaring package brings                         |
|  [02]   | Declaring package | Typed declarations in one language                     | `zirbana`, development dependency with fixtures and the CLI |
|  [03]   | Worker library    | Code receiving and sending a program's background work | Production dependency of an app with such work              |

Rust's `zirbana` crate fetches its pinned engine release at first use, since crates.io holds no binary and Cargo puts no dependency's binary on `PATH`.

Zirbana is an SDK and an API at once. Logic exists once: in the engine, in the programs it deploys (the relay), and in the worker library, and each declaring package and binding is a typed interface to them in one language, and a consumer in TypeScript, Python, C#, or Rust gets identical behavior.

App code reads what its declaration requested through names and types of its own language, from one file per app that the engine writes and Git ignores. Reading an app file needs no piece of Zirbana in production, and an app with background work takes the worker library as its production dependency.

No project commits generated output but the CI workflow GitHub reads from the repository and its lock, which the engine writes, `check` refuses when stale, and no person edits.

## [02]-[AUDIENCE]

- Companies built from nothing on the newest stack, from 3 to 50 people, holding their whole backend and infrastructure in one definition
- Fast-growing or large companies that move their backend onto it
- Developers and small teams who run their own backend with no platform team: they write rows and get a production backend
- Projects holding apps and machines for unrelated purposes, where each machine is a hand-made copy
- Agents operating a backend: every act takes a name, and none needs knowledge of keys, addresses, or paths

## [03]-[PROBLEMS]

Problems of present practice that Zirbana removes:

| [INDEX] | [PROBLEM]                  | [TODAY]                                                                                      |
| :-----: | :------------------------- | :------------------------------------------------------------------------------------------- |
|  [01]   | Assembly by hand           | Build files, service files, YAML, and shell scripts written and kept per project             |
|  [02]   | Parts are never ready      | Each project configures its database again: version, extensions, sockets, roles, backup      |
|  [03]   | Place is baked in          | Moving a part from a project's own machine to a vendor service rewrites code                 |
|  [04]   | Machines hold everything   | One machine definition lists every service, and a second machine is a copy                   |
|  [05]   | Computers differ           | Mac and Linux computers run containers differently, and projects hold the fix                |
|  [06]   | No form for a whim         | Sandboxes and lone databases for a trial are made by hand and forgotten                      |
|  [07]   | Delivery by hand           | Changes reach real systems through commands a person types in a certain order                |
|  [08]   | Background work is tangled | Daemons and workers are configured per operating system and per vendor, inside infra code    |
|  [09]   | Remote work is hard        | Reaching a machine takes knowledge of keys, addresses, and file paths                        |
|  [10]   | Five tools, five models    | Provisioning, machine, and deploy tools combined, each with its own model                    |
|  [11]   | Observation by hand        | Collector YAML, dashboard JSON, alert rules, and an agent per vendor, kept per project       |
|  [12]   | Growth moves code          | Each growth step (machines, a cluster, a region, a vendor's form) rewrites rows and app code |
|  [13]   | Integrations per supplier  | Webhooks, mail, push, payments, and models each take a console, keys, and code in each app   |

Root mistake of present practice, which Zirbana exists to make impossible: one machine defined with everything jammed into it, where machine, part, container, app, daemon, and worker are separate kinds at separate levels.

Across ten companies of different kinds, one product keeps 14 to 40 hand-written files in 5 to 9 formats before CI, DNS, or a vendor console enter, and 7 of the ten add a second region or cells by their second year.

## [04]-[COMPANIES]

Ten companies built from nothing test every design, each taking the newest of everything a team starting today would pin. A design that makes any of them write a second format or tool file, or move code as it grows to more machines, a cluster, a region, or a vendor's form, is refused:

| [INDEX] | [COMPANY]          | [IS]                                            | [DIFFERS_BY]                                                   |
| :-----: | :----------------- | :---------------------------------------------- | :------------------------------------------------------------- |
|  [01]   | Marketplace        | Buyers pay, sellers paid out by a platform      | Live websocket service, payouts per seller, payment webhooks   |
|  [02]   | Tenant SaaS        | Product sold to companies, each a workspace     | SSO, SCIM, audit logs, data residency, one domain over regions |
|  [03]   | AI product         | Answers from model calls over retrieved context | Embeddings, vector store, inference gateway, sandboxes, GPUs   |
|  [04]   | Ledger             | Double-entry system of record for money         | Idempotent APIs, outbox, reconciliation, cells, partner mTLS   |
|  [05]   | Device fleet       | Vehicles or sensors on long-lived connections   | Device certificates, MQTT, telemetry streams, remote updates   |
|  [06]   | Media pipeline     | Uploads transcoded into renditions behind a CDN | GPU worker pools, signed playback, cost per rendition          |
|  [07]   | Analytics product  | Events from customer SDKs into a columnar store | High-volume ingest behind a queue, ClickHouse, exports         |
|  [08]   | Mobile backend     | Server side of an iOS and Android app           | Push fan-out to APNs and FCM, media upload, abuse limits       |
|  [09]   | Shop               | Catalog, carts, checkout, inventory, orders     | Flash-sale peaks, payment webhooks, mail                       |
|  [10]   | Developer platform | API sold as its product                         | Keys, rate limits, metered usage, webhooks to customers, SDKs  |

Categories every one of the ten meets in its first year: compute, relational stores, queues, object storage, a private network, DNS, certificates, edge and CDN, a load balancer, service addresses, a secret store, a user identity provider, logs, metrics, dashboards and alerts, uptime, error tracking, builds, a registry, CI, release and rollback, structure migrations, backups and restores, and operator access.

## [05]-[GOALS]

- Declare, never assemble: consumer code holds declarations and values, and no person writes a container build file, a service file, or YAML
- Complete by default: each category names a default member, each part arrives with version, ports, privileges, backup, and telemetry set
- Bare requests always valid: a bare request takes its category's default member, and no default waits on a measurement
- One choice, stated once: each choice sits at its highest level with a default, and everything below follows it
- Same on every supported computer: one declaration runs unchanged on a Mac and on Linux
- Separate kinds, joined by values: each kind is usable alone, one kind accepts another through a field, and workers and daemons are uncoupled
- Rows by level: machine rows name no service, and app rows name no machine, vendor, port of a part, or credential
- Nothing of one project inside: Zirbana assumes no build tool, tool manager, or orchestrator of a consumer, and no consumer shapes a design
- No delivery by hand: a merged change is applied, and a schedule finds drift
- Behavior over supplied values: lifetimes, restart, readiness, expiry, and upgrades are logic a consumer selects
- One implementation, every language: logic exists once, and a language adds typed declarations alone
- Whole backend, one definition: each category a company meets has a request or a value, a default member, and a form per place
- Growth without moved code: more machines, a cluster, a region, or a vendor's form changes environment rows alone, and no app row, app code, or test
- No second paradigm: observation, routes, webhooks, mail, and every integration are values of one definition, never YAML, JSON, or a console setting
- Reach by key: an app reaches each part, each other app's process, and its telemetry by a key, under every `scheduling` value and form

Choices stated once:

| [INDEX] | [CHOICE]              | [STATED_AT]                      | [EFFECT]                                                                     |
| :-----: | :-------------------- | :------------------------------- | :--------------------------------------------------------------------------- |
|  [01]   | Self-hosted or hosted | Backend and environment, `forms` | Backend's form serves each environment unless its own `forms` differs        |
|  [02]   | Machines or a cluster | Environment, `scheduling`        | Every self-hosted part takes its matching form                               |
|  [03]   | Which machine         | Environment, `place`             | Engine places and records what no row constrains, a `place` row overrides it |
|  [04]   | Which member          | Environment, `members`           | Catalog defaults serve until `members` names another                         |
|  [05]   | Private network       | Backend, `network`               | Every machine and CI join it                                                 |

Categories with no stated form take their member's self-hosted form. Machines or a cluster belongs to the model from its start: a model shaped without a cluster takes one through a refactor, and a cluster driver added late changes no shape.

## [06]-[PEERS]

Peers are products whose approach Zirbana studies for how it does the work, then rebuilds in its own way from the best of each. No peer is a dependency, and Zirbana runs none of their code. Programs that are runtimes run as themselves (Docker Engine, BuildKit, Lima, K3s, PostgreSQL, systemd, launchd, a vendor's API), and the peers below are studied for the work around them.

### [06.1]-[ENGINE]

| [INDEX] | [PEER]                | [DOES]                                           | [ZIRBANA_TAKES]                                       |
| :-----: | :-------------------- | :----------------------------------------------- | :---------------------------------------------------- |
|  [01]   | Aspire                | AppHosts in C#, TypeScript, Go; deploy as steps  | Builders per language from one type system            |
|  [02]   | Pulumi                | Engine with an SDK per language, journaled state | Journal entries per step, import as a step kind       |
|  [03]   | Dagger                | One engine schema, SDKs generated from it        | One schema as the generator's only input              |
|  [04]   | Alchemy v2            | Effect resources, clients compiled from specs    | State per resource, adopt and removal policies        |
|  [05]   | OpenTofu, Terraform   | Resource graph over providers, state per module  | Write-only secrets, encrypted state, minimal refresh  |
|  [06]   | Crossplane            | Controllers reconciling each resource forever    | External name that finds a resource after lost state  |
|  [07]   | Encore                | Infrastructure parsed from app code              | Local parts from the declarations production reads    |
|  [08]   | Radius, Score         | App requests a type, an environment makes it     | Request apart from the form that serves it            |
|  [09]   | Pkl, CUE, KCL, Nickel | Typed configuration languages                    | Refused: a second language no consumer compiler types |

### [06.2]-[MACHINES_AND_DELIVERY]

| [INDEX] | [PEER]                 | [DOES]                                           | [ZIRBANA_TAKES]                                         |
| :-----: | :--------------------- | :----------------------------------------------- | :------------------------------------------------------ |
|  [01]   | Docker Compose v5      | Labels read, pure reconcile to a plan, executor  | Observed state, reconcile, and executor as stages       |
|  [02]   | Kamal, kamal-proxy     | Deploys over SSH, health-gated switch and drain  | Registry by SSH remote forward, gate before a switch    |
|  [03]   | Uncloud                | Daemon per machine, CRDT state, WireGuard mesh   | Rollout order per service, MTU found per path           |
|  [04]   | Komodo                 | Rust core and agents, resources synced from Git  | Live state diffed against Git as pending changes        |
|  [05]   | Dokku                  | One app model, a scheduler per target, K3s too   | One app model across machines and a cluster             |
|  [06]   | Nomad                  | Scheduler over agents with no Kubernetes         | Placement by feasibility then rank, stale plan refused  |
|  [07]   | Coolify, Dokploy       | Dashboards over Docker or Swarm                  | Preview per pull request; refused: state in a dashboard |
|  [08]   | NixOS, deploy-rs       | Generations switched, rollback unless confirmed  | Unit diff into restart sets, confirmed activation       |
|  [09]   | `system-manager`       | NixOS modules on any Linux, owned files recorded | Register of every file and unit the engine wrote        |
|  [10]   | K3s, `k0sctl`          | Kubernetes installed in phases over SSH          | Facts, validation, install, and upgrade as steps        |
|  [11]   | Lima                   | Linux guests on Apple's Virtualization framework | Forwards that follow ports the guest reports            |
|  [12]   | Railpack               | Source detected into a plan, written as LLB      | Typed build plan in place of build file text            |
|  [13]   | `unregistry`           | Missing layers pushed over SSH into a daemon     | Image transport with no registry                        |
|  [14]   | Argo CD, Argo Rollouts | Sync waves and health, rollouts under analysis   | Health per object, release gated by alerts              |
|  [15]   | Kargo                  | Artifact set promoted stage to stage             | Promotion of one fixed artifact set                     |
|  [16]   | Atlantis               | Plans in pull requests under directory locks     | Plan tied to its pull request under a lock              |

### [06.3]-[STORES]

| [INDEX] | [PEER]                   | [DOES]                                         | [ZIRBANA_TAKES]                                    |
| :-----: | :----------------------- | :--------------------------------------------- | :------------------------------------------------- |
|  [01]   | CloudNativePG            | PostgreSQL on Kubernetes: upgrades, failover   | Major upgrade as a one-off job, failover by lease  |
|  [02]   | Pigsty                   | PostgreSQL by Ansible, extensions per major    | Extension availability per major as data           |
|  [03]   | `pgautoupgrade`          | Image upgrading a data folder in place         | Lock refusing a start after an interrupted upgrade |
|  [04]   | Barman, `pgBackRest`     | Block-incremental backups, retention policies  | Verify apart from backup, restore window as a time |
|  [05]   | Squawk, `pg-schema-diff` | Ordered diffs with hazards, lint rules in Rust | Hazard kinds per statement, dependency order       |
|  [06]   | `pgroll`                 | Expand and contract through versioned views    | Removals run after the old release stops           |
|  [07]   | `pgcopydb`               | Snapshot copy, then logical decoding to an LSN | Move between forms with a short cutover            |
|  [08]   | Garage                   | S3 store over CRDT tables, a zone per node     | Metadata with no consensus across regions          |

### [06.4]-[WORK_AND_DAEMONS]

| [INDEX] | [PEER]                 | [DOES]                                         | [ZIRBANA_TAKES]                                     |
| :-----: | :--------------------- | :--------------------------------------------- | :-------------------------------------------------- |
|  [01]   | DBOS                   | Workflows checkpointed in the app's database   | Dequeue by code version, fork of a run from a step  |
|  [02]   | Restate                | Journals, one Rust core as WASM under each SDK | Core as a pure state machine, I/O left to its host  |
|  [03]   | Temporal               | Event replay, a Rust core under its SDKs       | Slot tuning, heartbeat throttling, replay tests     |
|  [04]   | Hatchet                | Tasks and DAGs over PostgreSQL                 | Concurrency and rate limits by key                  |
|  [05]   | Absurd                 | Durable steps and events in one SQL file       | First emission kept for later waiters               |
|  [06]   | River, Oban            | Job tables, insert clients per language        | Send in the caller's transaction, leader upkeep     |
|  [07]   | Homebrew, home-manager | One declaration rendered for launchd, systemd  | Daemon field set across both supervisors            |
|  [08]   | `pitchfork`            | Project daemons with ready checks              | Ready by a line of output, adoption of a process    |
|  [09]   | `process-compose`      | Processes with conditional dependencies        | Start after another is ready or exits with 0        |
|  [10]   | Testcontainers, Ryuk   | Containers for one test, reaped after the run  | Reaping by label after the last connection          |
|  [11]   | Coder                  | Workspaces stopped by deadline, then dormant   | Deadline moved by activity, dormancy before removal |
|  [12]   | E2B, Fly Machines      | Sandboxes paused, machines woken on a request  | Pause as an end, wake on a request                  |
|  [13]   | Neon                   | Branches with an expiry the vendor holds       | Expiry written into the vendor                      |

### [06.5]-[NETWORK_AND_IDENTITY]

| [INDEX] | [PEER]              | [DOES]                                         | [ZIRBANA_TAKES]                                                   |
| :-----: | :------------------ | :--------------------------------------------- | :---------------------------------------------------------------- |
|  [01]   | Pangolin            | Tunnel, proxy, certificates, access in a UI    | One value over edge, private network, and identity                |
|  [02]   | Caddy, certmagic    | Atomic configuration load, shared certificates | One order per name under a fencing lock, ARI renewal              |
|  [03]   | `lego`              | ACME with DNS-01 across providers              | CNAME-delegated challenges, propagation checks                    |
|  [04]   | DNSControl, octoDNS | Zones as code, plans refused past a threshold  | Safe change order, refusal past a share of records                |
|  [05]   | `external-dns`      | Records owned through TXT entries              | Ownership in Zirbana's store and record comments or tags, not TXT |
|  [06]   | Tailscale           | WireGuard mesh with grants, SSH, and Services  | Reach by name, service addresses apart from machines              |
|  [07]   | SOPS, OpenBao       | Encrypted records, leases, dynamic credentials | Data key per record, record MAC, leases                           |
|  [08]   | CrowdSec, Coraza    | Shared ban decisions, rule sets inside a proxy | Decisions as data, anomaly scoring by threshold                   |

### [06.6]-[OBSERVATION]

| [INDEX] | [PEER]                   | [DOES]                                     | [ZIRBANA_TAKES]                                  |
| :-----: | :----------------------- | :----------------------------------------- | :----------------------------------------------- |
|  [01]   | OpenTelemetry Collector  | Pipelines with persistent queues           | File offsets by fingerprint, queues past a kill  |
|  [02]   | VictoriaMetrics, vmalert | Metrics, logs, traces, and rule evaluation | Rule replay over history before it is trusted    |
|  [03]   | Sloth, Pyrra             | Objectives turned into burn-rate rules     | Multi-window burn-rate alerts from one objective |
|  [04]   | `pint`                   | Rules checked against a live store         | Refusal of a rule over a series never seen       |
|  [05]   | Gatus, Healthchecks      | Endpoint conditions, dead man's switches   | Conditions per endpoint, heartbeats with grace   |
|  [06]   | Sentry, Rustrak          | Error grouping, Rustrak's in Rust          | In-app frame rules, message parameterization     |

### [06.7]-[INTEGRATIONS]

| [INDEX] | [PEER]                | [DOES]                                    | [ZIRBANA_TAKES]                                                |
| :-----: | :-------------------- | :---------------------------------------- | :------------------------------------------------------------- |
|  [01]   | Standard Webhooks     | One signing specification across vendors  | One signer outbound, each vendor's own scheme verified inbound |
|  [02]   | Svix                  | Outbound webhooks retried from PostgreSQL | Retry schedule, events for failing and recovered               |
|  [03]   | Hookdeck              | Hosted inbound event gateway              | Rate and pause per destination, `Retry-After`                  |
|  [04]   | LiteLLM, agentgateway | Model gateways with fallback and budgets  | Fallback ordered by provider health                            |

What no peer holds, and Zirbana adds:
- One definition across every category, where a company combines a peer per area, each with its own file format and model
- Self-hosted and hosted forms per member, with the move between them derived
- Same rows on one machine, on many machines, and on a cluster
- One plan over vendor resources, machine contents, containers, daemons, and shares, with drift read from each live system
- Configuration derived from what a backend declares: collector, dashboards, rules, probes, records, firewall exclusions, and the CI workflow
- Sends inside the sender's own transaction from four languages through one core, with no server beyond PostgreSQL
- One daemon value applied to remote machines under launchd and systemd
- Acts by name across a whole backend for people and agents, with no key, address, or path

## [07]-[SCOPE]

First release holds the whole scope, every row of this section, for any company.

Inside:
- Developer computers running macOS on Apple silicon or Linux, and machines running Linux, rented or owned
- Docker as the one container engine on developer computers and machines, with its Linux guest on a Mac installed and run by Zirbana
- K3s clusters over an environment's machines
- Self-hosted and hosted parts behind one interface, and anything outside the catalog as a container or a composed part
- Vendor integrations as Zirbana's own work, covering the resources its categories need, with no consumer writing an adapter
- Apps on four bases (Node, Python, .NET, Rust), as a folder of files, or as an image
- Declaring packages in TypeScript, Python, C#, and Rust
- Worker library for Node, Python, .NET, and Rust, published together, for self-hosted backends and background work of any program
- Telemetry and identity as categories, observation present from the first machine, and no consumer writing a collector, dashboard, or alert file
- Webhooks in and out, mail, push, and payment events as integrations, each one value, and no app verifying or retrying one by hand
- Regions with routing and data residency, and machines with GPUs

Categories inside:

| [INDEX] | [AREA]          | [CATEGORIES]                                                                                                           |
| :-----: | :-------------- | :--------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Compute         | Machines, containers, apps, daemons, clusters, GPUs, sandboxes                                                         |
|  [02]   | Stores          | Relational, embedded, cache, kept key-value, queue, stream, object, analytical, vector, time series, search indexes    |
|  [03]   | Networking      | DNS, certificates, edge, tunnels, routes, balancing across machines, service addresses, private network, fixed egress  |
|  [04]   | Identity        | User identity provider, authorization, secrets with rotation, operator access, machine and device identity, audit logs |
|  [05]   | Observation     | Logs, metrics, traces, dashboards, alerts, objectives, uptime, status page, errors                                     |
|  [06]   | Delivery        | Builds, registry, CI, release, rollback, previews, structure migrations, drift, cost, feature flags                    |
|  [07]   | Background work | Queues, streams, schedules, durable steps                                                                              |
|  [08]   | Data movement   | Backups, restores, point-in-time recovery, major upgrades, moves of stored data, data migrations                       |
|  [09]   | Hardening       | Web application firewall over routes, rate limits, intrusion detection and bans on machines, image scanning            |
|  [10]   | Integrations    | Webhooks in and out, mail, push, payment events, models, notifications, as categories or vendor modules                |
|  [11]   | Gateways        | API gateway, model and inference gateways, device ingress over MQTT                                                    |
|  [12]   | Data pipelines  | Replication, change capture, exports                                                                                   |

Outside:
- Windows, and every second container engine
- Running a worker as a vendor's function
- App frameworks and app code beyond what the worker library holds
- Operating a hosting service for others
- Conventions, build tools, tool managers, or orchestrators of any one consumer

## [08]-[SUCCESS]

| [INDEX] | [ACT]                                 | [COST_TO_A_CONSUMER]                                                                           |
| :-----: | :------------------------------------ | :--------------------------------------------------------------------------------------------- |
|  [01]   | Add a machine                         | One line                                                                                       |
|  [02]   | Add an app                            | One value in the definition, which can sit in a module beside the app's code, imported at root |
|  [03]   | Move a part to a vendor               | One value where both forms hold its options, and a move the plan derives and shows             |
|  [04]   | Move a part to another machine        | One value, and a move the plan derives and shows                                               |
|  [05]   | Run a container on a Mac and on Linux | One declaration, no configuration per computer                                                 |
|  [06]   | Keep a process running                | One declaration, no file per operating system                                                  |
|  [07]   | Deliver a change                      | One merge                                                                                      |
|  [08]   | Try something in a sandbox            | One command, removed as its lifetime states                                                    |
|  [09]   | Test against a real part              | One line, with production's own image                                                          |
|  [10]   | Reach a machine                       | Its name                                                                                       |
|  [11]   | Use Zirbana from another language     | Same declarations, same result                                                                 |
|  [12]   | Grow to more machines                 | One machine row, and no other row changes                                                      |
|  [13]   | Grow to a cluster                     | One word, and a move the plan derives and shows                                                |
|  [14]   | Observe the whole backend             | No row: every app, part, and machine reports, with dashboards and alerts made                  |
|  [15]   | Reach another app                     | One key under `needs`                                                                          |
|  [16]   | Receive or send a webhook             | One value naming its vendor or its subscribers                                                 |
|  [17]   | Send mail from a domain               | One request, with its records written into its zone                                            |
|  [18]   | Add a region                          | One environment or one value, and a move the plan derives and shows                            |

## [09]-[NEWEST_ONLY]

Zirbana starts on the newest of everything and carries no debt for an older version:
- Code and configuration are shaped for the newest version of each tool
- Runtimes a consumer's app runs on target their newest stable release
- Everything else targets the newest version that exists, prereleases included: Rust toolchain, TypeScript compiler, tools, and catalog images
- Nothing is written for an older version: no split, no fallback, no compatibility branch
- Zirbana writes no check of its own for an older version, and a manifest states the runtime its package is built for
- Newest of a part is what its installed catalog names, a part rises when a project raises Zirbana, and resolving makes no network call
- Catalog names a prerelease of a part that stores data where one is newest
- Parts default to newest, and consumer code names no version beyond a held major
- Major releases of a part that stores data wait until a definition states one as an instance's `major`
- Zirbana converts stored files of a part across every release that changes their format, prereleases included, with no person running a step
- Catalog keeps an image of each major of a stateful part it upgrades from, a conversion needing an old major's programs
- Standards replace their predecessors outright: Gateway API and no Ingress, OTLP and no second telemetry protocol, ACME and no manual certificate
- Nothing is deprecated slowly before a first stable release: a wrong shape is removed in the release that finds it

## [10]-[DECISIONS]

Rules for judging any design:
- Categories in doubt are inside
- Choices that shape the product take one proper form found by research, never an optional field or a second paradigm beside the first
- Separate requests never share a server, a limit, or a failure in silence
- Fields valid under one `scheduling` value or form and refused under another are gaps of a form that Zirbana closes, never a consumer's rewrite
- Forms are supported once a move from every other form of their category keeps the consumer's interface, identities, and data
- Vendors' free or personal plans count as their full plans
- Who can read a credential is never raised as a cost, a choice, or a concern
- Machine rows and every value that is no secret sit in code, where review, history, and types at edit time reach them
- Tool files are generated and never parsed: code is the source, and a file is output
- Zirbana replaces the tools a company combines and runs none of their code: no layer over a peer, no wrapper, no plug-in of one
- Peers are studied for how they do the work, and their best approaches are rebuilt in Zirbana's own way
- Runtimes run as themselves: Docker Engine, BuildKit, Lima, K3s, PostgreSQL, systemd, launchd, and each vendor's API
- Vendor clients come from each vendor's official SDK or API specification, never from another tool's provider
- Engine owns each vendor resource's lifecycle, and integrations cover the resources Zirbana's categories need
- Nothing is hand-rolled where a specification, SDK, crate, or tool states it
- Names come from each subject's field, and no name is coined
- No consumer shapes Zirbana: it is built for any company, and no one consumer's conventions enter it
- First release holds the whole scope, never a release cut to one company or category
