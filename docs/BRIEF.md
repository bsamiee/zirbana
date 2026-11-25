# [BRIEF]

Brief for a new product in its own repository. It states what the product is, which problems it solves, who uses it and how, and what is decided. The product's name is Zirbana, from Persian زیربنا (zirbanā): substructure, infrastructure, literally under-building. Its repository and folder are lowercase `zirbana`.

## [01]-[PRODUCT]

The product is a software development kit for the whole backend and infrastructure of a company built from nothing: its machines, networks, stores, apps, background work, delivery, observation, and the vendor integrations between them. A project imports it in its own language and declares machines, containers, backend parts (a database, object storage, a cache, an analytical store, a reverse proxy, a telemetry pipeline), apps, background processes, and background work as short values in code. An engine this product includes makes real systems match those declarations and keeps them matched, from one machine to a cluster and from self-hosted to hosted, with no code moved.

Consumers state what they want. The product holds everything else: correct settings for each part, differences between one computer and another, how an app becomes an image, how a thing is started and kept running, how a change reaches a real system, and how a part is upgraded without losing its data.

The owner's purpose, in the owner's words: "an entire backend/infrastructure/full thing of a new company, being made root up, if they have this should be so clean, extendable, and simple", where "easily growing/adding machines, stores, cluster vs not none of that should matter, we handle all the logic/etc in our engine", so that a company has one definition "instead of dozens of sources, mixed files configs/per supplier/source headaches".

Three things are published, and they are one product:

| [INDEX] | [PIECE]           | [IS]                                                                                                | [A_CONSUMER_SEES]                                                 |
| :-----: | :---------------- | :-------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------- |
|  [01]   | Engine            | One program holding every piece of logic, with a command line                                       | A binary its declaring package brings, and a CLI                  |
|  [02]   | Declaring package | Typed declarations for one language: a small kernel, and builders generated from the engine's types | What a definition imports to declare, and a test to get a fixture |
|  [03]   | Worker library    | Code that runs inside a program: receiving and sending background work                              | What app code imports, only where it has such work                |

App code reads what its declaration requested with names and types of its own language, and no project commits generated output for it:
- App code in every language reads one file the engine writes per app, which Git ignores
- Nothing of this product enters production for it

It is an SDK and an API at once: the engine has one schema and one document format, and each declaring package is that schema's typed face in one language. Logic is written once, in the engine, and a consumer in TypeScript, Python, or C# gets identical behavior.

## [02]-[AUDIENCE]

- Companies built from nothing on the newest stack, from a team of three to fifty, which hold their whole backend and infrastructure in one definition, and a fast-growing or large company that rebuilds onto it
- Developers and small teams who run their own backend and want no platform team: they write rows and get a production backend
- Projects that hold several apps and several machines for unrelated purposes, where each machine today is a hand-made copy
- Agents that operate a backend: every act takes a name, and nothing needs knowledge of keys, addresses, or paths
- First consumer is Rasm, after this product exists, and no convention of Rasm enters this product

## [03]-[PROBLEMS]

Problems of present practice that it removes:

| [INDEX] | [PROBLEM]                  | [TODAY]                                                                                    |
| :-----: | :------------------------- | :----------------------------------------------------------------------------------------- |
|  [01]   | Assembly by hand           | Build files, service files, YAML, and shell scripts written and kept per project           |
|  [02]   | Parts are never ready      | Each project configures its database again: version, extensions, sockets, roles, backup    |
|  [03]   | Place is baked in          | Moving a part from a project's own machine to a vendor service rewrites code               |
|  [04]   | Machines hold everything   | One machine definition lists every service, and a second machine is a copy                 |
|  [05]   | Computers differ           | Mac and Linux computers run containers differently, and projects hold the fix              |
|  [06]   | No form for a whim         | Sandboxes and lone databases for a trial are made by hand and forgotten                    |
|  [07]   | Delivery by hand           | Changes reach real systems through commands a person types in a certain order              |
|  [08]   | Background work is tangled | Daemons and workers are configured per operating system and per vendor, inside infra code  |
|  [09]   | Remote work is hard        | Reaching a machine takes knowledge of keys, addresses, and file paths                      |
|  [10]   | Five tools, five models    | A project combines a provisioning tool, a machine tool, a deploy tool, and more            |
|  [11]   | Observation by hand        | Collector YAML, dashboard JSON, alert rules, and an agent per vendor, kept per project     |
|  [12]   | Growth moves code          | A second machine, a cluster, a region, or a vendor's form rewrites rows and app code       |
|  [13]   | Integrations per supplier  | Webhooks, mail, push, payments, and models each take a console, keys, and code in each app |

`research/rasm-audit.md` records one real project with every one of these problems, and `research/ORIGIN.md` keeps the owner's words on finding them. The mistake found there is the one this product exists to make impossible: one machine was defined with everything jammed into it, where machine, part, container, app, daemon, and worker are separate kinds at separate levels.

`research/coverage.md` measures these problems in ten companies of different kinds: one product keeps 14 to 40 hand-written files in 5 to 9 formats before CI, DNS, or a vendor console enter, and 7 of the ten add a second region or cells by their second year.

## [04]-[GOALS]

- Declare, never assemble: consumer code holds declarations and values, and no person writes a container build file, a service file, or YAML
- Complete by default: each part arrives with version, ports, privileges, backup, and telemetry set, and a bare declaration is valid
- One choice, stated once: each choice sits at its highest level with a default, and everything below follows it
- Same on every supported computer: one declaration runs unchanged on a Mac and on Linux
- Separate kinds, joined by values: each kind is usable alone, and one kind accepts another through a field
- Nothing of one project inside: the product assumes no build tool, tool manager, or orchestrator of a consumer
- No delivery by hand: a merged change is applied, and a schedule finds drift
- Behavior, not passed values alone: lifetimes, restart, readiness, expiry, and upgrades are logic a consumer selects
- One implementation, every language: logic exists once, and a language adds typed declarations alone
- Newest only: section 09 states this as a rule of the product
- Whole backend, one definition: each category that a company built from nothing meets in its first year has a request or a value, a default member, and a form for each place
- Growth without moved code: one machine, several, a cluster, another region, or a vendor's form changes environment rows alone, and no app row, app code, or test changes
- No second paradigm: observation, routes, webhooks, mail, and every integration are values of the same definition, and no consumer writes YAML, JSON, or a console setting for one
- Ten companies as the test of a design: a shape is held against the ten companies of `research/coverage.md`, and one that makes any of them move code as it grows, or keep a second file, is refused

Choices that are stated once:

| [INDEX] | [CHOICE]                   | [STATED_AT]                      | [EFFECT]                                                                                                         |
| :-----: | :------------------------- | :------------------------------- | :--------------------------------------------------------------------------------------------------------------- |
|  [01]   | Self-hosted or hosted      | Backend and environment, `forms` | Each category takes the backend's form in every environment, and an environment's `forms` names one that differs |
|  [02]   | Machines or a cluster      | Environment, `scheduling`        | Every self-hosted part takes its form for that choice                                                            |
|  [03]   | Which machine              | Environment, `place`             | The engine places and records what no row constrains, and one `place` row places a thing elsewhere               |
|  [04]   | Which member of a category | Environment, `members`           | Catalog defaults serve until `members` names another                                                             |
|  [05]   | Private network            | Backend, `network`               | Every machine and CI join it                                                                                     |

## [05]-[KINDS]

What a consumer can declare or use:

| [INDEX] | [KIND]      | [IS]                                                                                                                                      | [CONSUMER_STATES]                              | [PLANE] |
| :-----: | :---------- | :---------------------------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------- | :------ |
|  [01]   | Backend     | Private network, each category's form, apps, and environments, with repository, zones, secret store, store of state, and registry derived | `network` with machines, and `forms`           | Declare |
|  [02]   | Machine     | Rented or owned computer, as capacity alone                                                                                               | Vendor value of plan and region, or an address | Declare |
|  [03]   | Environment | Machines with the choices of section 04                                                                                                   | Machines, and choices that differ              | Declare |
|  [04]   | Part        | Ready backend part from the catalog, self-hosted or hosted                                                                                | Part name, with optional values                | Declare |
|  [05]   | App         | Program in its project folder, its processes, settings, and parts it needs                                                                | Source and needs                               | Declare |
|  [06]   | Container   | Docker container for any purpose, with a lifetime                                                                                         | Image and values                               | Declare |
|  [07]   | Daemon      | Program a host's own supervisor runs directly                                                                                             | Command, and how it is kept                    | Declare |
|  [08]   | Operation   | Connect, read logs, run a command, make a sandbox                                                                                         | A name                                         | Act     |
|  [09]   | Fixture     | Catalog part started for one test                                                                                                         | Part value, or a key of `needs`                | Test    |
|  [10]   | Worker      | Background work of any program: queue, stream, schedule                                                                                   | Handler and its source                         | Run     |
|  [11]   | Vendor      | One module per vendor a consumer uses                                                                                                     | Its credential, once                           | Declare |

`SHAPE.md` states the four planes and draws each kind as a consumer writes it. Rules that hold across kinds:
- Machine rows name no service, and app rows name no machine, vendor, port of a part, or credential
- A machine holds a fixed baseline this product writes and sits in one environment, and everything else on it is a container or a declared daemon
- Each catalog category has members this product integrates, each a choice a consumer can set, and one of them is the default a bare request takes
- Anything outside the catalog is a container or a composed part
- Each category has self-hosted forms through its members and, where vendors sell one, a hosted form behind the category's interface
- Self-hosted forms hold every setting this product integrates, and hosted forms hold the options of that vendor's service this product integrates
- Options a chosen form lacks are refused at planning with that option named, before anything changes
- Parts default to the newest release that the installed release of this product names, and consumer code names no version beyond a held major
- Major releases of a part that stores data convert its stored files, and this product runs that conversion itself
- A major release of a part that stores data is held until a writer states it, as `major` of an instance
- App database structure is declared as a wanted state in a folder of SQL, compared with a live database, and each difference applied
- An app's source is its project folder on a named base, and the engine builds its image inside a container
- Docker is the one container engine on a developer computer and on a machine, and on a Mac the product installs, configures, and runs its Linux guest through Lima
- A cluster is K3s that this product installs on an environment's machines, and no consumer meets its container runtime
- Container lifetime is ephemeral, expiring with an optional renewing condition, or stable
- Daemon and keep are two words: a daemon is a program that launchd on a Mac or systemd on Linux runs directly, and keep is the value that states how any continuously running thing is kept
- App and worker processes are containers that Docker keeps, and a daemon holds a worker only on a host with no Docker
- Under `scheduling: 'cluster'` an app process and a container are workloads, and a daemon stays a systemd unit on each node its `place` row names
- Workers are neutral: one builder serves any kind of background work, in a backend or outside one, and knows nothing of infrastructure
- The worker library is for self-hosted backends and for general worker creation in any program
- Vendor integrations belong to this product, and no consumer writes an adapter for one
- An app reaches every part, every other app's process, and its environment's telemetry by a key of its declaration, and the engine holds the address behind that key under every `scheduling` value and form
- A field valid under one `scheduling` value or form and refused under another is a gap of a form, which the product closes, and never a rewrite left to a consumer
- A move of stored data is derived by the plan from a changed machine or form and carried out after the merge, and `move` of an instance states another method

## [06]-[PEERS]

Products that cover one part of this one. None found matches it whole, and each shows that its part works in practice:

| [INDEX] | [PEER]                            | [COVERS]                                                                | [STOPS_AT]                                             | [KIND]      |
| :-----: | :-------------------------------- | :---------------------------------------------------------------------- | :----------------------------------------------------- | :---------- |
|  [01]   | Pulumi                            | Vendor resources declared in real code                                  | Machine contents, parts, lifetimes                     | Account     |
|  [02]   | SST                               | Own components and CLI over an existing engine                          | AWS and Cloudflare components                          | App         |
|  [03]   | Aspire                            | App and its needs in code: run, test, deploy                            | Machines and repository settings                       | App         |
|  [04]   | Encore                            | Resources declared in app code, test databases                          | Its own framework and paid cloud                       | App         |
|  [05]   | Alchemy                           | Machines, Docker, secrets, and a code host in code, with plan and drift | TypeScript alone, own client per vendor                | Whole form  |
|  [06]   | Radius, Score                     | App asks for a type, environment picks its form                         | YAML, and Radius needs Kubernetes                      | Part        |
|  [07]   | NixOS, comin, nixos-anywhere      | Machine and services in code, applied from Git                          | Hosted vendors, a Mac, app requests                    | Machine     |
|  [08]   | Pigsty, CloudNativePG             | PostgreSQL with extensions and backup preset                            | One part, on Ansible or Kubernetes                     | Part        |
|  [09]   | Kamal, Coolify, Dokploy, Uncloud  | Apps and databases on a person's own machines                           | YAML, Compose files, or a dashboard, no drift check    | App         |
|  [10]   | Dokku                             | One app model on plain machines and on K3s                              | Apps alone, by commands typed on a host                | Environment |
|  [11]   | Dagger                            | Engine, one schema, generated SDK per language                          | Lifetime of one pipeline run                           | Whole form  |
|  [12]   | Lima, Colima                      | Docker on a Mac inside a Linux guest                                    | Configured by each person or project                   | Container   |
|  [13]   | Incus                             | Containers and VMs, ephemeral on request                                | Imperative commands                                    | Container   |
|  [14]   | Coder                             | Sandbox from a template, stopped when idle                              | Development workspaces                                 | Operation   |
|  [15]   | Hosted sandboxes (E2B, Modal)     | Sandbox through an API, stopped when idle                               | Machines of that vendor alone                          | Operation   |
|  [16]   | Fly.io Machines                   | Machine stopped when idle, started on request                           | One vendor's platform                                  | Container   |
|  [17]   | Testcontainers                    | Containers that live for one test run                                   | Tests alone, a library per language over one reaper    | Fixture     |
|  [18]   | `launchd`, `systemd`              | Process started, kept running, and stopped                              | One system each, own file format                       | Daemon      |
|  [19]   | Cloudflare Workers, job queues    | Background work by request, queue, or schedule                          | One vendor, or one store each                          | Worker      |
|  [20]   | Temporal                          | One core in Rust under an SDK per language                              | Durable workflows alone                                | Worker      |
|  [21]   | CloudNativePG, pgautoupgrade      | PostgreSQL major upgrade run without a person                           | One part                                               | Part        |
|  [22]   | pgschema, Atlas                   | Database structure applied from a declared state                        | Structure of one database kind                         | Part        |
|  [23]   | Railpack, Cloud Native Buildpacks | Image from source with no build file                                    | Detection by an outside project, or a second toolchain | App         |
|  [24]   | Kamal, SST, Fly.io                | Image built and released with a deploy                                  | A build file a consumer writes                         | App         |
|  [25]   | .NET SDK, ko, Jib                 | Image assembled from a host build with no daemon                        | Output that is portable alone                          | App         |

Rows rest on `DESIGN.md`, `research/iac-tools.md`, `research/backend-map.md`, `research/engine-and-sdk.md`, `research/packaging-and-workers.md`, `research/builder-review.md`, and `research/postgres-19.md`. That search covered the systems those files name and proves no absence beyond them.

Alchemy is the nearest overlap: it creates servers, networks, DNS, and volumes at a machine vendor and covers Docker, a secret store, and a code host, with plan, drift, and state stores in its core. It is one language, and it drives each vendor API through its own generated client. Dokku is the one peer that runs one model on plain machines and on K3s, and its K3s side requires a registry, cert-manager, and a storage class.

What this product adds is its shape, since most parts exist:
- One kit, where a project today combines five or more of those peers, each with its own file format and its own idea of a machine, a part, and an app
- One declaration style across machines, parts, containers, daemons, and apps, in the consumer's own language
- One place for each choice of section 04, where each peer fixes that choice or leaves it to its user
- Lifetimes, restart, readiness, and upgrades as built-in behavior of any container or part, where peers offer each for one kind of thing
- Far less code for a consumer than any combination of peers, and far less code in this product than one library per language

## [07]-[SCOPE]

Inside:
- Developer computers running macOS on Apple silicon or Linux, and machines running Linux, rented or owned
- Docker as container engine on developer computers and machines, and K3s clusters over those machines
- Self-hosted parts and hosted parts behind one interface
- Apps on four bases (Node, Python, .NET, Rust), as a folder of files, or as an image
- Declaring in TypeScript, Python, and C#, then Rust, with TypeScript built first
- A worker library for Node, Python, .NET, and Rust, built together
- Every category a company built from nothing meets in its first year, ranked in `research/coverage.md`: compute, stores, networking with service addresses and balancing across machines, identity and secrets, observation with its dashboards, alerts, uptime, and errors, delivery with rollback and restore, background work with durable steps and webhooks both ways, data movement, and mail, push, payments, and models as categories or vendor modules
- Regions, and machines with GPUs, after the cluster step

Outside:
- Windows, and every second container engine
- Running a worker as a vendor's function, in the first spec
- App frameworks and app code beyond what the worker library holds
- Operating a hosting service for others
- Conventions, build tools, tool managers, or orchestrators of any one consumer

## [08]-[SUCCESS]

| [INDEX] | [ACT]                                 | [COST_TO_A_CONSUMER]                                                                 |
| :-----: | :------------------------------------ | :----------------------------------------------------------------------------------- |
|  [01]   | Add a machine                         | One line                                                                             |
|  [02]   | Add an app                            | One file in that app's folder, one line at root                                      |
|  [03]   | Move a part to a vendor               | One value where both forms hold its options, and the move the plan derives and shows |
|  [04]   | Move a part to another machine        | One value, and the move the plan derives and shows                                   |
|  [05]   | Run a container on a Mac and on Linux | One declaration, no configuration per computer                                       |
|  [06]   | Keep a process running                | One declaration, no file per operating system                                        |
|  [07]   | Deliver a change                      | One merge                                                                            |
|  [08]   | Try something in a sandbox            | One command, removed as its lifetime states                                          |
|  [09]   | Test against a real part              | One line, with production's own image                                                |
|  [10]   | Reach a machine                       | Its name                                                                             |
|  [11]   | Use the product from another language | Same declarations, same result                                                       |
|  [12]   | Grow to several machines              | One machine row, and no other row changes                                            |
|  [13]   | Grow to a cluster                     | One word, and the move the plan derives and shows                                    |
|  [14]   | Observe the whole backend             | No row: every app, part, and machine reports, with dashboards and alerts made        |
|  [15]   | Reach another app                     | One key under `needs`                                                                |
|  [16]   | Receive or send a webhook             | One value naming its vendor or its subscribers                                       |
|  [17]   | Send mail from a domain               | One request, with its records written into the zone                                  |
|  [18]   | Add a region                          | One environment or one value, and the move the plan derives and shows                |

## [09]-[NEWEST_ONLY]

A rule of the product, set by its owner so that nothing old is carried from its first day:
- Code and configuration are shaped for the newest version of each tool
- A runtime that a consumer's app must run on targets its newest stable release: Node 26, Python 3.15, .NET 11
- Everything else is shaped for the newest version that exists, an alpha, a beta, a preview, or a release candidate included: the Rust toolchain, the TypeScript compiler, tools, and catalog images
- Nothing is written for an older version: no split, no fallback, no compatibility branch
- The product writes no check of its own for an older version, and a manifest states the runtime its package is built for, which that ecosystem's installer reads
- Newest of a part is the version the installed catalog names, a part rises when a project raises this product, and resolving makes no network call
- The catalog names a prerelease of a part that stores data where one is the newest: PostgreSQL's default major was 19 from its release candidate on, and 19.0 was released on 2026-11-19
- One exception serves upgrades: the catalog keeps an image of each major of a stateful part it can upgrade from, since a conversion needs the old major's programs
- A standard replaces its predecessors outright: Gateway API and no Ingress, OTLP and no second telemetry protocol, ACME and no manual certificate
- Nothing is deprecated slowly before a first stable release: a wrong shape is removed in the release that finds it
- `ARCHITECTURE.md` section 07 lists what a release is shaped for, each version read on the day it was written, and `research/versions.md` records the facts behind that list

The owner's reason, in the owner's words: "the point is we land day one on the newest, so that essentially becomes the debt we will need to keep, not adding more now unnecessarily".

## [10]-[DECISIONS]

| [INDEX] | [DECISION]                                                                                                                                                                                                             | [DECIDED]                                                                                                       |
| :-----: | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------- |
|  [01]   | Product sits in its own repository and is planned before it is built                                                                                                                                                   | 2026-11-12                                                                                                      |
|  [02]   | Kinds of section 05 are separate, and workers and daemons are uncoupled                                                                                                                                                | 2026-11-12                                                                                                      |
|  [03]   | Vendor integrations are part of this product                                                                                                                                                                           | 2026-11-12                                                                                                      |
|  [04]   | Docker is its one container engine, and its Mac guest is the product's work                                                                                                                                            | 2026-11-12                                                                                                      |
|  [05]   | Supported systems are macOS and Linux                                                                                                                                                                                  | 2026-11-12                                                                                                      |
|  [06]   | Container lifetime is ephemeral, expiring with optional renewal, or stable                                                                                                                                             | 2026-11-12                                                                                                      |
|  [07]   | No dependence on a consumer's tool manager                                                                                                                                                                             | 2026-11-12                                                                                                      |
|  [08]   | Machines or a cluster is one `scheduling` choice of an environment, and a cluster is part of the model from the first build                                                                                            | Owner, 2026-11-14                                                                                               |
|  [09]   | Machines are declared in any number, and the engine places what no `place` row constrains and records each placement                                                                                                   | 2026-11-12; owner, 2026-11-25: `on` leaves for derived placement (`DESIGN.md` decisions [623] and [630])        |
|  [10]   | Each category's form is one value of `forms`, stated on the backend for every environment with machines and on an environment only where it differs, the member's self-hosted form its default                         | 2026-11-12; owner, 2026-11-25: `hosting` leaves (`DESIGN.md` decisions [620] and [631])                         |
|  [11]   | Each part is complete by default, and each category holds members the product integrates                                                                                                                               | 2026-11-12                                                                                                      |
|  [12]   | Parts default to newest, and the product performs upgrades of stored data                                                                                                                                              | 2026-11-12                                                                                                      |
|  [13]   | Reverse proxy members are Traefik and nginx, one instance on every machine of an environment without a cluster, over every replica, and Traefik is the default and is built first                                      | Owner, 2026-11-14; placement by `DESIGN.md` decision [635], 2026-11-25                                          |
|  [14]   | Static sites run as file-server containers under every reverse proxy member                                                                                                                                            | 2026-11-13                                                                                                      |
|  [15]   | Response caching is one `responseCache` value of a reverse proxy member, outside the first build                                                                                                                       | Builder review, 2026-11-14                                                                                      |
|  [16]   | Engine is written in Rust, and every builder of a declaring package is generated from its types                                                                                                                        | 2026-11-13                                                                                                      |
|  [17]   | Parts missing in Rust are separate helper programs behind a thin adapter                                                                                                                                               | 2026-11-13                                                                                                      |
|  [18]   | OpenTofu runs beneath the engine for vendor resources, unseen by consumers                                                                                                                                             | 2026-11-13                                                                                                      |
|  [19]   | One repository and one version for engine, declaring packages, and worker library                                                                                                                                      | 2026-11-13                                                                                                      |
|  [20]   | Newest only, as section 09 states                                                                                                                                                                                      | 2026-11-13                                                                                                      |
|  [21]   | Workers are a neutral builder for any background work, not for backends alone                                                                                                                                          | 2026-11-13                                                                                                      |
|  [22]   | Newest is the version the installed catalog names, and resolving makes no network call                                                                                                                                 | Owner, 2026-11-14                                                                                               |
|  [23]   | A major release of a part that stores data is held until a writer states it, as `major` of an instance                                                                                                                 | Owner, 2026-11-14                                                                                               |
|  [24]   | One generated GitHub Actions file plans on a pull request and applies on merge                                                                                                                                         | Owner, 2026-11-14                                                                                               |
|  [25]   | The Rust worker crate is published with the first languages, and declaring in Rust comes fourth                                                                                                                        | Owner, 2026-11-14                                                                                               |
|  [26]   | A definition is a module whose backend value its declaring package's runner writes as one document, and declaring needs no live protocol                                                                               | Council review, 2026-11-14, and owner, 2026-11-24: "proper/real approach no unusual workarounds for py or ts"   |
|  [27]   | Declaring is built for TypeScript first, then Python and C#, then Rust                                                                                                                                                 | Owner, 2026-11-14                                                                                               |
|  [28]   | App code reads the names and types its declaration requested in its own language, and no project commits generated output for it                                                                                       | Owner, 2026-11-24                                                                                               |
|  [29]   | One store holds everything stored: files under a user's home for `local` alone, and for a backend with machines one bucket at the object storage form of its `forms`, derived and recorded at the first apply          | Builder review, 2026-11-14; owner, 2026-11-25: the store derived (`DESIGN.md` decision [620])                   |
|  [30]   | Daemon is a kind a host's supervisor runs, and keep is the value of how a thing is kept                                                                                                                                | Council review, 2026-11-14                                                                                      |
|  [31]   | A machine is rented or owned, holds a fixed baseline, and sits in one environment                                                                                                                                      | Council review, 2026-11-14                                                                                      |
|  [32]   | Two packages per language, named by role: `zirbana` and the worker package                                                                                                                                             | Owner, 2026-11-14                                                                                               |
|  [33]   | A runtime a consumer's app runs on targets its newest stable release, and everything else is shaped for the newest version, a prerelease included, with no code for an older one                                       | Owner, 2026-11-14                                                                                               |
|  [34]   | Running a worker as a vendor's function is outside the first spec, and the worker library serves self-hosted backends and any program                                                                                  | Owner, 2026-11-14                                                                                               |
|  [35]   | The product's name is Zirbana, and its repository and folder are lowercase `zirbana`                                                                                                                                   | Owner, 2026-11-14                                                                                               |
|  [36]   | The repository is `github.com/bsamiee/zirbana`, private, under the MIT license of its `LICENSE`                                                                                                                        | Owner, 2026-11-14, and the license 2026-11-24                                                                   |
|  [37]   | Every category names its default member, a bare request is always valid, and no default waits on a measurement                                                                                                         | Owner, 2026-11-14                                                                                               |
|  [38]   | Defaults are PostgreSQL, SQLite, DuckDB, ClickHouse, Valkey, SeaweedFS for object storage, and the worker's own SQL on PostgreSQL for a queue and for a stream                                                         | Builder review, 2026-11-14; amended by `DESIGN.md` decisions [560] and [572], 2026-11-25                        |
|  [39]   | The catalog can name a prerelease of a part that stores data, and PostgreSQL's default major is 19, released on 2026-11-19                                                                                             | Owner, 2026-11-14                                                                                               |
|  [40]   | `Zirbana` on NuGet is one library package that holds the engine, and no .NET tool package exists                                                                                                                       | Owner, 2026-11-14                                                                                               |
|  [41]   | A declaring package is a hand-written kernel and builders generated from annotated Rust types, committed and checked in CI, with no general client generator                                                           | Owner, 2026-11-14                                                                                               |
|  [42]   | `rust` is an app base in the first build                                                                                                                                                                               | Owner, 2026-11-14                                                                                               |
|  [43]   | On a Linux developer computer with no Docker the engine installs it with Docker's own script at a pinned version and adds its user to the `docker` group, asking for sudo once                                         | Owner, 2026-11-14                                                                                               |
|  [44]   | A cluster is K3s that the product installs on an environment's machines, and two environments never share one                                                                                                          | Builder review, 2026-11-14                                                                                      |
|  [45]   | Connection values and settings reach a process under one prefix, `ZIRBANA_`                                                                                                                                            | Builder review, 2026-11-14                                                                                      |
|  [46]   | An app's source is its project folder on a named base, and the engine builds its image inside a container                                                                                                              | Builder review, 2026-11-14                                                                                      |
|  [47]   | The product assumes no build tool, tool manager, or orchestrator of a consumer, and a base knows its own ecosystem's package manager                                                                                   | Builder review, 2026-11-14                                                                                      |
|  [48]   | Every app image is a registry reference by digest: tunnelled over SSH to a machine, and held by a registry the engine derives under a cluster                                                                          | Builder review, 2026-11-14; owner, 2026-11-25: the registry derived                                             |
|  [49]   | Reconciliation is push, from a person's computer or from CI                                                                                                                                                            | Builder review, 2026-11-14                                                                                      |
|  [50]   | Worker sources are `queue`, `stream`, and `schedule`, and `memory()` is a queue with no store                                                                                                                          | Builder review, 2026-11-14                                                                                      |
|  [51]   | Fixture and ephemeral cleanup belong to one detached engine process per user                                                                                                                                           | Builder review, 2026-11-14                                                                                      |
|  [52]   | Identity and telemetry are categories outside the first build, replaced by decision [71]                                                                                                                               | Builder review, 2026-11-14                                                                                      |
|  [53]   | The PostgreSQL member uses no outside tool where the server does the job, and one tool each for structure, backup, and pooling, a queue and a stream being the worker's own SQL                                        | Owner, 2026-11-14 and 2026-11-24; amended by `DESIGN.md` decision [560], 2026-11-25                             |
|  [54]   | No name or structure of the repository is coined: each crate, folder, and file has an ordinary name that named projects use                                                                                            | Owner, 2026-11-14                                                                                               |
|  [55]   | Crates are `types`, `document`, `resolver`, `planner`, `executor`, `drivers`, `catalog`, `providers`, `store`, `codegen`, the binary `zirbana`, `worker`, and `worker-c`                                               | Architecture review, 2026-11-14                                                                                 |
|  [56]   | Language packages sit under `packages`, golden documents under `tests/fixtures`, live tests in `live-tests`, and the interface description is `zirbana.schema.json`                                                    | Architecture review, 2026-11-14                                                                                 |
|  [57]   | Planning and execution are separate crates, and the traits of procedures sit in `types`                                                                                                                                | Architecture review, 2026-11-14                                                                                 |
|  [58]   | A build's input is the working tree as Git would commit it, written as one Git tree object whose id names it, and nothing is refused for being uncommitted or for its size                                             | Build-input research, 2026-11-14                                                                                |
|  [59]   | A rebuild is decided by a hash over the tree ids of an app's paths, its generated Dockerfile, and its base pins                                                                                                        | Build-input research, 2026-11-14                                                                                |
|  [60]   | An app's paths are every manifest of the workspace, its root files, and the source of its closure, read with nothing kept by a consumer                                                                                | Build-input research, 2026-11-14                                                                                |
|  [61]   | The product knows bases and nothing else of a consumer's build, and `build`, `cache`, and `env` of a source value are plain configuration a project states                                                             | Owner, 2026-11-14                                                                                               |
|  [62]   | A builder fetches a build's input with Git from the deploying computer, and Git is in a machine's baseline                                                                                                             | Build-input research, 2026-11-14                                                                                |
|  [63]   | The engine's crates build on one pinned nightly, the date Rasm's lint library builds on, and `zirbana-worker` and the development package `zirbana` build on Rust's newest stable release (`DESIGN.md` decision [504]) | Owner, 2026-11-24, amended by the owner's choice of stable for the worker that day (`DESIGN.md` decision [504]) |
|  [64]   | The worker library is one crate, `worker`, and no `-core` crate exists                                                                                                                                                 | Owner, 2026-11-24                                                                                               |
|  [65]   | A trial runs before the step that needs it, as a live test that stays                                                                                                                                                  | Owner, 2026-11-24                                                                                               |
|  [66]   | A catalog member is one file until it has a second form                                                                                                                                                                | Owner, 2026-11-24                                                                                               |
|  [67]   | Each vendor and member owns its option types in its own file, and crate `document`, above `catalog` and `providers`, holds the document type that names them                                                           | Owner, 2026-11-24                                                                                               |
|  [68]   | Replaces decision [28]'s committed accessor file: each app reads one file the engine writes in its language, which Git ignores                                                                                         | Owner, 2026-11-24                                                                                               |
|  [69]   | The product is the whole backend and infrastructure of a company built from nothing, and ten companies of different kinds are the test of each design                                                                  | Owner, 2026-11-24: "an entire backend/infrastructure/full thing of a new company, being made root up"           |
|  [70]   | Growth from one machine to several, to a cluster, to another region, or to a vendor's form moves no code, and a refusal that forces one is a gap of a form                                                             | Owner, 2026-11-24: "cluster vs not none of that should matter"                                                  |
|  [71]   | Replaces decision [52]: telemetry and identity are categories inside the product, observation built with the first machine, and no consumer writes a collector, dashboard, or alert file                               | Owner, 2026-11-24: "observations? dashboards? integrations for managing all of that headache, otel/similar"     |
|  [72]   | Webhooks in and out, mail, push, and payment events are integrations of the product, each one value, and no app verifies or retries one by hand                                                                        | Owner, 2026-11-24: "workers, connections/transport, webhooks, etc so easy to add/set"                           |

Decision [08] places `scheduling` in the model and the schema from step [01] of `ARCHITECTURE.md` section 08, and builds the cluster driver and each member's cluster form at its last step. Until then a plan refuses `'cluster'` by name. Its reason is the owner's: adding a cluster to a model shaped without one is a refactor, and building its driver late is not.

Decision [18] replaces the Pulumi recommendation of `research/iac-tools.md`. That review chose Pulumi in part because its programs are written in real languages, and this product supplies that surface itself.

Decision [24] is no workflow builder: it is one file, in YAML because GitHub accepts no other form, so that nobody deploys by hand.

Decision [27] changes no scope. Section 07 lists every language, and what the first build holds so that a later language costs a kernel and a generator target is in `ARCHITECTURE.md` section 04.

Decision [32] names `zirbana` as a development dependency that holds declaring, test fixtures, the CLI, and the engine, and the worker package as a production dependency of an app that receives or sends work. `SHAPE.md` section 09 draws the lines each language adds, and `ARCHITECTURE.md` section 04.3 states how the engine arrives through each registry.

Decision [35] gives every name that follows: the CLI `zirbana`, the declaring package `zirbana` on npm and PyPI and `Zirbana` on NuGet, the worker library `@zirbana/worker`, `zirbana-worker`, and `Zirbana.Worker`, per-platform packages under the `@zirbana` scope, the variable prefix `ZIRBANA_`, and the identity prefix `zirbana.<backend>.<environment>.<name>`.

Decision [38] is one edited line of the catalog per default. `DESIGN.md` section 06 lists every category with its members, and `DESIGN.md` section 06.6 names the tools of decision [53].

Decisions [55] to [57] rest on a reading of 31 Rust repositories that `research/rust-architecture.md` records. "The engine" stays the word of every file for the program, and only its crate is named `zirbana`. `ARCHITECTURE.md` section 06 draws the tree.

Decisions [58] to [60] and [62] rest on `research/build-input.md`, and `DESIGN.md` section 09 states the input, its snapshot, an app's paths, and how a builder fetches them. Decision [61] is the owner's: a build is what each project configures, and no tool of one consumer is a design input.

Decision [68] rests on `research/accessor-shapes.md`, which tried each form with the real compilers, and on the accessor research before it, and `SHAPE.md` section 05.1 draws it.

## [11]-[DOCUMENTS]

| [INDEX] | [FILE]                              | [HOLDS]                                                                                                 | [STANDING]                  |
| :-----: | :---------------------------------- | :------------------------------------------------------------------------------------------------------ | :-------------------------- |
|  [01]   | `BRIEF.md`                          | This brief                                                                                              | Governs every other file    |
|  [02]   | `SHAPE.md`                          | End state as a consumer writes and runs it                                                              | Specification               |
|  [03]   | `DESIGN.md`                         | Model: levels, catalog, images, lifetimes, daemons, reconciliation                                      | Specification               |
|  [04]   | `ARCHITECTURE.md`                   | How this repository builds the product, and its trials                                                  | Specification               |
|  [05]   | `STANDARD.md`                       | Rust standard: the gate, the crate ledger, and the pipeline of work                                     | Specification               |
|  [06]   | `research/backend-map.md`           | Every area and category of a backend, with candidates                                                   | Reference                   |
|  [07]   | `research/engine-and-sdk.md`        | How one core serves many languages, and what to reuse                                                   | Reference, 2026-11-13       |
|  [08]   | `research/packaging-and-workers.md` | How peers split packages, and how worker systems reach languages                                        | Reference, 2026-11-14       |
|  [09]   | `research/builder-review.md`        | How peers implement what this product builds, read from their source                                    | Reference, 2026-11-14       |
|  [10]   | `research/postgres-19.md`           | What PostgreSQL 19 provides, and which tools run on it                                                  | Reference, 2026-11-14       |
|  [11]   | `research/rust-architecture.md`     | How 31 Rust repositories lay out workspaces, crates, tests, and packages                                | Reference, 2026-11-14       |
|  [12]   | `research/names.md`                 | How projects are named, and checks of candidate names                                                   | Reference, 2026-11-14       |
|  [13]   | `research/versions.md`              | Newest version and newer prerelease of each tool the product stands on                                  | Reference, 2026-11-24       |
|  [14]   | `research/build-input.md`           | What a build's input is in peers, in Git, in BuildKit, and in Rust                                      | Reference, 2026-11-14       |
|  [15]   | `research/shapes.md`                | Every shape a consumer can state, read from the specs, with their gaps                                  | Reference, 2026-11-24       |
|  [16]   | `research/worker-contract.md`       | Each promise of the worker library, and what each named crate provides                                  | Reference, 2026-11-24       |
|  [17]   | `research/resolver.md`              | What the catalog and the resolver must build, read from the specs                                       | Reference, 2026-11-24       |
|  [18]   | `research/crates.md`                | Which crate owns each concern at its newest release, and what it replaces                               | Reference, 2026-11-24       |
|  [19]   | `research/this-computer.md`         | What phase 05 must build, read from the specs and each program's source                                 | Reference, 2026-11-24       |
|  [20]   | `research/parts.md`                 | What phase 06 must build, read from the specs and each product's source                                 | Reference, 2026-11-24       |
|  [21]   | `research/environment.md`           | What the environment and vendors slices of phase 03 must state, with their gaps                         | Reference, 2026-11-24       |
|  [22]   | `research/queue-store.md`           | How far pgmq holds each queue promise on PostgreSQL 19, and what closes the rest                        | Reference, 2026-11-24       |
|  [23]   | `research/ready-probes.md`          | Every way the engine can learn that a container serves, with trials on Colima                           | Reference, 2026-11-24       |
|  [24]   | `research/reachability.md`          | What each consumer must reach, from where, in seven worked cases                                        | Reference, 2026-11-24       |
|  [25]   | `research/declaring-forms.md`       | What a consumer writes for each vendor and member value, and what the generator must emit               | Reference, 2026-11-24       |
|  [26]   | `research/docker-access.md`         | How the engine comes to hold a Docker it can reach on Linux, with trials on fresh guests                | Reference, 2026-11-24       |
|  [27]   | `research/queue-alternatives.md`    | Every store but pgmq that could hold the queue on PostgreSQL 19, with what each asks of a consumer      | Reference, 2026-11-24       |
|  [28]   | `research/option-types.md`          | Where 13 Rust projects keep option types owned by many members, and nine layouts held against the rules | Reference, 2026-11-24       |
|  [29]   | `research/one-machine.md`           | What phase 07 must build, read from the specs, with its gaps                                            | Reference, 2026-11-24       |
|  [30]   | `research/accessor-mechanisms.md`   | How app code in each language can read what its declaration requested, by trial                         | Reference, 2026-11-24       |
|  [31]   | `research/accessor-consumers.md`    | What a consumer writes to read what its app requested, case by case                                     | Reference, 2026-11-24       |
|  [32]   | `research/accessor-peers.md`        | How peers hand app code its resources, read at source                                                   | Reference, 2026-11-24       |
|  [33]   | `research/accessor-shapes.md`       | Each form of reading what an app requested, tried with the real compilers                               | Reference, 2026-11-24       |
|  [34]   | `research/coverage.md`              | What ten companies built from nothing need of a whole backend, against this product                     | Reference, 2026-11-24       |
|  [35]   | `research/iac-tools.md`             | Tools the engine could stand on                                                                         | Reference, verdict replaced |
|  [36]   | `research/rasm-audit.md`            | One real project with the problems of section 03                                                        | Record                      |
|  [37]   | `research/first-brief.md`           | Brief of 2026-11-12, whose sketches `SHAPE.md` replaces                                                 | Record, replaced by this    |
|  [38]   | `research/ORIGIN.md`                | Owner's words that started this work                                                                    | Record, binds nothing       |

Where two files disagree, a lower row yields to a higher one. Reference files rest mostly on pages read by research agents, and each lists what it could not verify.
