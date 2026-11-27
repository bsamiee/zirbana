# [BRIEF]

Zirbana is a software development kit for the whole backend and infrastructure of a company built from nothing, with an engine written in Rust. Its name is Persian زیربنا (zirbanā): substructure, infrastructure, literally under-building, and its repository and folder are lowercase `zirbana`.

## [01]-[PRODUCT]

Zirbana covers a company's machines, networks, stores, apps, background work, delivery, observation, and vendor integrations between them. A project imports it in its own language and declares machines, containers, backend parts (a database, object storage, a cache, an analytical store, a reverse proxy, a telemetry pipeline), apps, background processes, and background work as short values in code. Its engine makes real systems match what a project declares and keeps them matched, from one machine to a cluster and from self-hosted to hosted, with no code moved.

Consumers state what they want, and Zirbana holds everything else: correct settings for each part, differences between one computer and another, how an app becomes an image, how a thing starts and stays running, how a change reaches a real system, and how a part upgrades without losing its data. A company keeps one definition in place of dozens of sources, files, and settings per supplier.

Published pieces form one product:

| [INDEX] | [PIECE]           | [IS]                                                      | [CONSUMER_SEES]                                         |
| :-----: | :---------------- | :-------------------------------------------------------- | :------------------------------------------------------ |
|  [01]   | Engine            | One program holding every piece of logic, with a CLI      | Binary its declaring package brings                     |
|  [02]   | Declaring package | Hand-written kernel and builders generated from engine    | `zirbana`, development dependency with fixtures and CLI |
|  [03]   | Worker library    | Code in a program that receives and sends background work | Production dependency of an app with such work          |

Zirbana is an SDK and an API at once. Its engine holds one schema and one document format, and each declaring package is a typed interface to the schema in one language. Logic exists once, in the engine, and a consumer in TypeScript, Python, C#, or Rust gets identical behavior.

App code reads what its declaration requested through names and types of its own language, from one file per app that the engine writes and Git ignores. No project commits generated output, and reading needs no piece of Zirbana in production.

## [02]-[AUDIENCE]

- Companies built from nothing on the newest stack, from 3 to 50 people, holding their whole backend and infrastructure in one definition
- Fast-growing or large companies that move their backend onto it
- Developers and small teams who run their own backend with no platform team: they write rows and get a production backend
- Projects holding apps and machines for unrelated purposes, where each machine is a hand-made copy
- Agents operating a backend: every act takes a name, and none needs knowledge of keys, addresses, or paths
- Rasm, its first consumer once Zirbana exists, with no convention of Rasm entering Zirbana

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

One real project held every problem of the table. Its root mistake is the one Zirbana exists to make impossible: one machine defined with everything jammed into it, where machine, part, container, app, daemon, and worker are separate kinds at separate levels.

Across ten companies of different kinds, one product keeps 14 to 40 hand-written files in 5 to 9 formats before CI, DNS, or a vendor console enter, and 7 of the ten add a second region or cells by their second year.

## [04]-[COMPANIES]

Ten companies built from nothing test every design, each taking the newest of everything a team starting today would pin. A design that makes any of them write a second file, or move code as it grows to more machines, a cluster, a region, or a vendor's form, is refused:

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
- Nothing of one project inside: Zirbana assumes no build tool, tool manager, or orchestrator of a consumer, and no consumer's tool shapes a design
- No delivery by hand: a merged change is applied, and a schedule finds drift
- Behavior over supplied values: lifetimes, restart, readiness, expiry, and upgrades are logic a consumer selects
- One implementation, every language: logic exists once, and a language adds typed declarations alone
- Whole backend, one definition: each category a company meets in its first year has a request or a value, a default member, and a form per place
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

Products covering one part of Zirbana, none matching it whole, each showing its part works in practice:

| [INDEX] | [PEER]                            | [COVERS]                                        | [STOPS_AT]                                  |
| :-----: | :-------------------------------- | :---------------------------------------------- | :------------------------------------------ |
|  [01]   | Pulumi                            | Vendor resources declared in real code          | Machine contents, parts, lifetimes          |
|  [02]   | SST                               | Own components and CLI over another engine      | AWS and Cloudflare components               |
|  [03]   | Aspire                            | App and its needs in code: run, test, deploy    | Machines and repository settings            |
|  [04]   | Encore                            | Resources declared in app code, test databases  | Own framework and paid cloud                |
|  [05]   | Alchemy                           | Machines, Docker, secrets, code host, drift     | TypeScript alone, own client per vendor     |
|  [06]   | Radius, Score                     | App asks for a type, environment picks its form | YAML, and Radius needs Kubernetes           |
|  [07]   | NixOS, comin, nixos-anywhere      | Machine and services in code, applied from Git  | Hosted vendors, a Mac, app requests         |
|  [08]   | Pigsty, CloudNativePG             | PostgreSQL with extensions and backup preset    | One part, on Ansible or Kubernetes          |
|  [09]   | Kamal, Coolify, Dokploy, Uncloud  | Apps and databases on a person's own machines   | YAML, Compose, or a dashboard, no drift     |
|  [10]   | Dokku                             | One app model on plain machines and on K3s      | Apps alone, by commands typed on a host     |
|  [11]   | Dagger                            | Engine, one schema, generated SDK per language  | Lifetime of one pipeline run                |
|  [12]   | Lima, Colima                      | Docker on a Mac inside a Linux guest            | Configured by each person or project        |
|  [13]   | Incus                             | Containers and VMs, ephemeral on request        | Imperative commands                         |
|  [14]   | Coder                             | Sandbox from a template, stopped when idle      | Development workspaces                      |
|  [15]   | E2B, Modal                        | Sandbox through an API, stopped when idle       | Own vendor's machines alone                 |
|  [16]   | Fly.io Machines                   | Machine stopped when idle, started on request   | One vendor's platform                       |
|  [17]   | Testcontainers                    | Containers living for one test run              | Tests alone, a library per language         |
|  [18]   | `launchd`, `systemd`              | Process started, kept running, and stopped      | One system each, own file format            |
|  [19]   | Cloudflare Workers, job queues    | Background work by request, queue, or schedule  | One vendor, or one store each               |
|  [20]   | Temporal                          | One core in Rust under an SDK per language      | Durable workflows and standalone activities |
|  [21]   | CloudNativePG, pgautoupgrade      | PostgreSQL major upgrade run without a person   | One part                                    |
|  [22]   | `pgschema`, Atlas                 | Database structure applied from declared state  | Structure of one database kind              |
|  [23]   | Railpack, Cloud Native Buildpacks | Image from source with no build file            | Outside detection, or a second toolchain    |
|  [24]   | Kamal, SST, Fly.io                | Image built and released with a deploy          | Build file a consumer writes                |
|  [25]   | .NET SDK, ko, Jib                 | Image assembled from a host build, no daemon    | Output portable alone                       |

Alchemy overlaps most: it creates servers, networks, DNS, and volumes at a machine vendor, covers Docker, a secret store, and a code host, and holds plan, drift, and state stores in its core, in one language with a generated client per vendor API. Dokku alone runs one model on plain machines and on K3s, and its K3s side requires a registry, cert-manager, and a storage class.

Most parts exist, and Zirbana adds its shape:
- One kit, where a project combines five or more peers, each with its own file format and its own idea of a machine, a part, and an app
- One declaration style across machines, parts, containers, daemons, and apps, in the consumer's own language
- One place for each choice of a backend and its environments, where each peer fixes the choice or leaves it to its user
- Lifetimes, restart, readiness, and upgrades as built-in behavior of any container or part, where peers offer each for one kind of thing
- Far less code for a consumer than any combination of peers, and far less code in Zirbana than one library per language

## [07]-[SCOPE]

Inside:
- Developer computers running macOS on Apple silicon or Linux, and machines running Linux, rented or owned
- Docker as the one container engine on developer computers and machines, with its Linux guest on a Mac installed and run by Zirbana
- K3s clusters over an environment's machines
- Self-hosted and hosted parts behind one interface, and anything outside the catalog as a container or a composed part
- Vendor integrations as modules of Zirbana, with no consumer writing an adapter
- Apps on four bases (Node, Python, .NET, Rust), as a folder of files, or as an image
- Declaring in TypeScript first, then Python and C#, then Rust
- Worker library for Node, Python, .NET, and Rust, published together, for self-hosted backends and background work of any program
- Telemetry and identity as categories, observation present from the first machine, and no consumer writing a collector, dashboard, or alert file
- Webhooks in and out, mail, push, and payment events as integrations, each one value, and no app verifying or retrying one by hand
- Regions, and machines with GPUs

Categories inside, each one a company built from nothing meets in its first year:

| [INDEX] | [AREA]          | [CATEGORIES]                                                                                   |
| :-----: | :-------------- | :--------------------------------------------------------------------------------------------- |
|  [01]   | Compute         | Machines, containers, apps, clusters, GPUs                                                     |
|  [02]   | Stores          | Relational, cache, kept key-value, queue, stream, object, analytical                           |
|  [03]   | Networking      | DNS, certificates, edge, routes, balancing across machines, service addresses, private network |
|  [04]   | Identity        | User identity provider, secrets                                                                |
|  [05]   | Observation     | Logs, metrics, traces, dashboards, alerts, uptime, errors                                      |
|  [06]   | Delivery        | Builds, registry, CI, release, rollback, structure migrations                                  |
|  [07]   | Background work | Queues, streams, schedules, durable steps                                                      |
|  [08]   | Data movement   | Backups, restores, moves of stored data                                                        |
|  [09]   | Hardening       | Web application firewall over routes, intrusion detection on machines                          |
|  [10]   | Integrations    | Webhooks in and out, mail, push, payment events, models, as categories or vendor modules       |

Outside:
- Windows, and every second container engine
- Running a worker as a vendor's function, in the first specification
- App frameworks and app code beyond what the worker library holds
- Operating a hosting service for others
- Conventions, build tools, tool managers, or orchestrators of any one consumer

## [08]-[SUCCESS]

| [INDEX] | [ACT]                                 | [COST_TO_A_CONSUMER]                                                               |
| :-----: | :------------------------------------ | :--------------------------------------------------------------------------------- |
|  [01]   | Add a machine                         | One line                                                                           |
|  [02]   | Add an app                            | One file in its folder, one line at root                                           |
|  [03]   | Move a part to a vendor               | One value where both forms hold its options, and a move the plan derives and shows |
|  [04]   | Move a part to another machine        | One value, and a move the plan derives and shows                                   |
|  [05]   | Run a container on a Mac and on Linux | One declaration, no configuration per computer                                     |
|  [06]   | Keep a process running                | One declaration, no file per operating system                                      |
|  [07]   | Deliver a change                      | One merge                                                                          |
|  [08]   | Try something in a sandbox            | One command, removed as its lifetime states                                        |
|  [09]   | Test against a real part              | One line, with production's own image                                              |
|  [10]   | Reach a machine                       | Its name                                                                           |
|  [11]   | Use Zirbana from another language     | Same declarations, same result                                                     |
|  [12]   | Grow to more machines                 | One machine row, and no other row changes                                          |
|  [13]   | Grow to a cluster                     | One word, and a move the plan derives and shows                                    |
|  [14]   | Observe the whole backend             | No row: every app, part, and machine reports, with dashboards and alerts made      |
|  [15]   | Reach another app                     | One key under `needs`                                                              |
|  [16]   | Receive or send a webhook             | One value naming its vendor or its subscribers                                     |
|  [17]   | Send mail from a domain               | One request, with its records written into its zone                                |
|  [18]   | Add a region                          | One environment or one value, and a move the plan derives and shows                |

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
- Zirbana converts stored files of a part across a major release itself, with no person running a step
- Catalog keeps an image of each major of a stateful part it upgrades from, a conversion needing an old major's programs
- Standards replace their predecessors outright: Gateway API and no Ingress, OTLP and no second telemetry protocol, ACME and no manual certificate
- Nothing is deprecated slowly before a first stable release: a wrong shape is removed in the release that finds it

## [10]-[RULINGS]

Rules for judging any design:
- Categories in doubt are inside
- Choices that shape the product take one proper form found by research, never an optional field or a second paradigm beside the first
- Separate requests never share a server, a limit, or a failure in silence
- Fields valid under one `scheduling` value or form and refused under another are gaps of a form that Zirbana closes, never a consumer's rewrite
- Vendors' free or personal plans count as their full plans
- Who can read a credential is never raised as a cost, a choice, or a concern
- Machine rows and every value that is no secret sit in code, where review, history, and types at edit time reach them
- Tool files are generated and never parsed: code is the source, and a file is output
