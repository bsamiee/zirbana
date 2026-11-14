# [DESIGN]

Model of the product `BRIEF.md` defines: its kinds and levels, how a form is chosen for each part, its catalog, scheduling, lifetimes, daemons, workers, and reconciliation. `SHAPE.md` states what a consumer writes, and `ARCHITECTURE.md` states how this repository builds it. Scope is macOS and Linux. Systems that no decision of `BRIEF.md` names appear here as evidence alone. Bracketed numbers cite rows of section 17. `<name>` stands for a value a writer chooses.

## [01]-[VERDICT]

Every part of the described product runs in production somewhere, and no system found joins all parts:
- Requests separated from forms chosen per environment exist in Radius, Score, Crossplane, and Humanitec [01] [02] [03] [04]
- App models written in a general-purpose language exist in Aspire, Encore, and SST [05] [06] [07]
- Machines declared whole in code exist in NixOS, with unattended install and deployment by Git push [08] [09] [10]
- PostgreSQL with extensions, pooling, and backup preset exists in Pigsty and CloudNativePG [11] [12]
- One definition feeding development, test, and deployment exists in Aspire and Encore [05] [06]
- Reconciliation without typed commands exists in comin, Crossplane, and Pulumi Deployments [03] [09] [20]
- Values of one module accepted by a field of another, with no glue module, exist in Dagger [13]

Limits of each system decide what remains to build:
- Radius, Crossplane, and CloudNativePG run on Kubernetes and declare in YAML, and Score declares in YAML and applies nothing [01] [02] [03] [11]
- Aspire and Encore model app and resources, and no page read of either declares a rented machine or repository settings [05] [06]
- NixOS covers machine and services in Nix, hosted vendors and repository settings sit outside it [08]
- Pigsty covers PostgreSQL on Linux through Ansible inventory files [12]

Unbuilt part: one product that holds account resources, machines, a catalog with a self-hosted and a hosted form per member, apps, sandboxes, and fixtures, on rented or owned Linux machines, with a cluster or without one. Section 14 states its cost.

## [02]-[TERMS]

Words for each part, each with its field term and source:

| [INDEX] | [PLAIN_WORD]                | [FIELD_TERM]          | [MEANING]                                                        | [SOURCE]   |
| :-----: | :-------------------------- | :-------------------- | :--------------------------------------------------------------- | :--------- |
|  [01]   | Host, VPS                   | Machine               | Linux system with an address, rented or owned                    | [17]       |
|  [02]   | Container for a tool        | Application container | One prebuilt program per container                               | [15]       |
|  [03]   | Container as a sandbox      | System container      | Full Linux distribution sharing a kernel with its machine        | [15]       |
|  [04]   | Database and its kind       | Backing service       | Service an app consumes over a network                           | [21]       |
|  [05]   | Kind of thing               | Resource type         | Interface a request names, with inputs and connection outputs    | [01]       |
|  [06]   | Self-hosted or hosted       | Implementation        | How one resource type is made in one place                       | [01] [22]  |
|  [07]   | Who supplies it             | Capability provider   | Vendor or own machine behind an implementation                   | [22]       |
|  [08]   | Whole set of ready things   | Catalog               | Resource types with their implementations                        | [11]       |
|  [09]   | App                         | Workload              | Built program with its resource requests                         | [02]       |
|  [10]   | Where it runs               | Compute environment   | Target that takes workloads (machine group, vendor functions)    | [05]       |
|  [11]   | Setup for a purpose         | Environment           | Named place with its choices of form                             | [01]       |
|  [12]   | How long a thing stays      | Lifetime              | When a thing stops existing: ephemeral, expiring, or stable      | [05]       |
|  [13]   | Making reality match        | Reconciliation        | Agent observes actual state and applies desired state            | [23]       |
|  [14]   | Reality moved               | Drift                 | Gap between actual resources and recorded state                  | [20]       |
|  [15]   | Nginx and its kind          | Reverse proxy         | Server that takes public requests and forwards each to an app    | [31]       |
|  [16]   | Site                        | Route                 | Host name and path sent to one app port, with its certificate    | [02]       |
|  [17]   | Background process          | Daemon                | Program a host's own supervisor starts, keeps running, and stops | [42] [43]  |
|  [18]   | Background work of an app   | Worker process        | Process type that handles tasks apart from HTTP requests         | [39]       |
|  [19]   | How a thing is kept running | Keep                  | Value that states start, restart, attempts, readiness, and stop  | Section 08 |

This file writes four of those terms in the words of `BRIEF.md`: part for a backing service, category for a resource type and member for each product that fills one, form for an implementation, and app for a workload.

Radius calls a form a recipe, Score a provisioner, Humanitec a resource definition, and Crossplane a composition [01] [02] [03] [04]. Account resource is a description coined here for repository, DNS zone, private network, and secret-store project, as no source read gives one term for them. Keep is a word coined here too, for one value that each supervisor reads in its own form.

Twelve-factor states the central split: app code makes no distinction between a locally run service and a third-party one, and a deploy swaps one for another by changing a resource handle in config [21]. CNCF states the same for a platform: providers maintain backing implementations, and a platform is a thin consistent layer over them [22]. Score draws the remaining line between workload configuration an app owns and infrastructure configuration a platform owns [02].

## [03]-[KINDS]

Kinds of `BRIEF.md` section 05, each usable alone:

| [INDEX] | [KIND]      | [HOLDS]                                                              | [CARRIED_OUT_BY]                 | [PRODUCES]                           |
| :-----: | :---------- | :------------------------------------------------------------------- | :------------------------------- | :----------------------------------- |
|  [01]   | Account     | Repository, DNS zones, private network, secret store, store of state | Engine, at apply                 | Account facts and credentials        |
|  [02]   | Machine     | Capacity alone: a vendor value, or an address of an owned machine    | Engine, at apply                 | Machine value, address and endpoint  |
|  [03]   | Environment | Machines, `on`, `hosting`, `scheduling`, `forms`                     | Engine, at resolve               | Form and placement of every part     |
|  [04]   | Part        | Catalog member with its defaults and forms                           | Engine, at apply                 | Instances, shares, connection values |
|  [05]   | App         | Source, needs, settings, and processes                               | Engine, at apply                 | Image, routes, releases              |
|  [06]   | Container   | Image, values, and a lifetime                                        | Engine, at apply or at once      | Container value                      |
|  [07]   | Daemon      | Command a host's own supervisor runs, with `keep`                    | Engine, through a supervisor     | Daemon value                         |
|  [08]   | Operation   | Connect, logs, exec, sandbox, and plan by name                       | Engine, at once                  | Sessions, reports, sandboxes         |
|  [09]   | Fixture     | Part value started for one test                                      | Engine, for one scope            | Connection values                    |
|  [10]   | Worker      | Handler and its source                                               | Worker library, inside a program | Background work done                 |
|  [11]   | Vendor      | Machines, code host, DNS, secrets, and hosted forms                  | Engine, at apply                 | Vendor values and form values        |

Rules that keep kinds apart:
- No kind holds logic of another: workers know nothing of infrastructure, and daemons know nothing of containers
- Kinds join through fields alone: a field of one shape accepts a value another kind produces
- Values that cross between kinds follow rules [02] and [05] of `SHAPE.md` section 02
- Each field has a default, and a consumer of one kind never declares another to use it
- The product takes paths, credentials, and build outputs from its caller and names no build tool or tool manager
- Vendor modules hold each integration (a machine vendor, a code host, a DNS host, a secret store), and a consumer imports those it uses
- Consumers pass values a vendor module produces, never an adapter for a vendor
- Packages per language are two, named by role, as `ARCHITECTURE.md` section 04.3 states, and nothing here depends on that split

Fields that join them, as `SHAPE.md` section 03 draws each:

| [INDEX] | [SHAPE]                                          | [FIELD]                                    | [ACCEPTS]                                                                         | [DEFAULT]                                |
| :-----: | :----------------------------------------------- | :----------------------------------------- | :-------------------------------------------------------------------------------- | :--------------------------------------- |
|  [01]   | Backend                                          | `account`, `apps`, `environments`, `local` | Vendor values, app values, environment values                                     | None, and `local` exists unstated        |
|  [02]   | Account                                          | `secrets`, `store`                         | Secret store value, bucket value                                                  | No `store`: files under the user's home  |
|  [03]   | Machine                                          | Second argument                            | Vendor value of plan and region, or `ssh` value of an owned machine               | None                                     |
|  [04]   | Environment                                      | `machines`, `on`, `scheduling`             | Machine values, one of them as default, and one word of `scheduling`              | `on` is its one machine, and `'machine'` |
|  [05]   | Environment                                      | `forms`, `backup`                          | Form values                                                                       | None                                     |
|  [06]   | Environment                                      | `instances`, `containers`, `daemons`       | Part instances, container values, daemon values                                   | Instances derived, others none           |
|  [07]   | Environment                                      | `place`, `routes`, `settings`              | Rows that pair a process with a machine, a zone with a target, an app with values | Routes derived, others none              |
|  [08]   | App                                              | Second argument                            | Source value                                                                      | None                                     |
|  [09]   | App                                              | `needs`                                    | Part requests, unnamed or named                                                   | None                                     |
|  [10]   | App                                              | `settings`                                 | `setting` and `secret` values                                                     | None                                     |
|  [11]   | App                                              | `processes`                                | Process rows                                                                      | One `web` process                        |
|  [12]   | Part instance, container, daemon                 | `on`                                       | Machine value                                                                     | `on` of its environment                  |
|  [13]   | Daemon, container, app process, self-hosted part | `keep`                                     | Keep value                                                                        | Per kept thing, section 08.2             |
|  [14]   | Container, sandbox                               | `lifetime`                                 | Lifetime value                                                                    | Per row of section 10                    |
|  [15]   | Fixture, sandbox                                 | First argument                             | Part value, or an image for a sandbox                                             | None                                     |
|  [16]   | Reverse proxy member                             | `responseCache`                            | A plain object                                                                    | None, responses pass uncached            |
|  [17]   | Catalog member a consumer composes               | `container`                                | Container value                                                                   | None, each member states one             |

Precedent for that form:
- Dagger modules accept a `Service` or `Container` of another module through a constructor argument, with no glue module [13]
- Aspire adds each resource kind as its own package (`Aspire.Hosting.PostgreSQL`) beside one AppHost file [05]
- Radius keeps resource types and recipe packs apart from environments [01]
- NixOS keeps modules in nixpkgs apart from a machine's configuration [08]

Consumers hold rows and nothing else. A consuming repository states account, machine, and environment rows in one place and app rows beside each app, and each change is one small edit:
- New machine: one machine row
- New environment: one environment row
- New app: rows in its own folder, and one line at root
- New member of a category: one catalog member
- Self-hosted to hosted: one word, or one value under `forms`, with data moved as section 14 states
- Machines to cluster: one word, with data moved as section 14 states

Logger setup is a fair comparison for every kind. A program configures its logger once where it starts, and code logs through one interface without knowing a destination. Here a backend states values once where it starts, and code that needs a machine, a container, a daemon, or a worker receives one configured.

## [04]-[LEVELS]

Levels of a backend and what a declaration at each one states:

| [INDEX] | [LEVEL]     | [STATES]                                                   | [DEPENDS_ON]       |
| :-----: | :---------- | :--------------------------------------------------------- | :----------------- |
|  [01]   | Account     | Repository, DNS zones, private network, secret store       | Vendor credentials |
|  [02]   | Machine     | Name, and a vendor value or an address of an owned machine | Account            |
|  [03]   | Environment | Name, machines, `on`, `hosting`, `scheduling`, `forms`     | Machines, catalog  |
|  [04]   | Instance    | One running part (PostgreSQL server `main`)                | Environment        |
|  [05]   | App         | Source, needs, settings, and processes                     | Environment        |

Rules that separate levels:
- Machines hold capacity alone, a machine row names no service
- Environments place instances on machines or at vendors, and an environment with one machine places every self-hosted instance there
- An environment's `on` is its default machine: implied with one machine, required with several, and a plan refuses by name without it
- `on` is also a field of what an environment declares (an instance, a container, a daemon), and an app process moves by a `place(process, machine)` row
- A machine is in one environment
- A rented machine is created through its vendor's provider, and an owned one is reached by `ssh`, with its key in the account's secret store by machine name
- Apps request a share of an instance (database on a server, bucket in a store, key prefix in a cache), never a server
- Environments own instances, and an instance outlives every app that takes a share of it
- Instances are derived: a first request for a member in an environment creates one shared instance there
- An explicit instance replaces the derived one for its member in that environment, and only a second instance of one member states `serves`
- An app row states no instance class: a dedicated instance is a second one whose `serves` names that app
- An unnamed request is private to its app under the id `<app>.<key>`, and a named request is shared by passing its value
- Catalog members hold every setting a writer never repeats (version policy, ports, sockets, roles, tuning, backup, metrics)
- Each level reads outputs of its dependency alone: apps read connection values, instances machine facts, machines account facts

Score separates share from server in its default provisioners: `postgres` provisions a database on a shared instance and `postgres-instance` a dedicated instance [02].

Ten machines for unrelated purposes are ten machine rows and as many environments as purposes, since an environment groups machines with choices of form [01]. Placement is one field (`on`) whose default is its environment's own `on`, and it accepts a machine value, so each language's compiler checks that a named machine exists. Swapping a machine edits that one value, and a hundred machine rows are a hundred values that field accepts.

```mermaid
flowchart LR
    rows["App rows"] -->|part and options| request["Request"]
    request --> choice{"Form"}
    environment["Environment rows"] -->|hosting, scheduling, forms| choice
    catalog["Catalog member"] -->|forms| choice
    choice -->|self-hosted| placed["Instance on a machine or in a cluster"]
    choice -->|hosted| bought["Instance at a vendor"]
    placed --> share["Share"]
    bought --> share
    share -->|connection values| rows
```

## [05]-[DECLARATIONS]

`SHAPE.md` section 03 draws every declaration. This section states how a form is chosen for each request, and what follows for a writer.

Choice of form for a request follows one order, most specific winning:
1. Form value for its category under `forms` of an environment
2. `hosting` and `scheduling` of that environment, mapped through forms its catalog member states
3. Sole form of a member that has one, where `hosting` has no effect

Radius applies that order to parameters, environment values overriding recipe-pack values, and Humanitec to definitions, most specific criteria winning [01] [04].

`SHAPE.md` section 03.2 states values and defaults of `hosting` and `scheduling`, and how `hosting: 'vendor'` finds its vendor.

Consequences for a writer:
- App rows never name a form, vendor, machine, port of a part, or credential
- One edited word moves every category of an environment between self-hosted and hosted, and one value under `forms` moves one category
- Options a form lacks fail planning with part, option, and form named, before any change applies
- Connection values reach an app as environment variables, one per output of a member, named `<KEY>_<PROPERTY>` from its `needs` keys (`DB_URL`, `FILES_BUCKET`)
- App code reads them through an accessor file the engine generates per app, in that app's language, as `SHAPE.md` section 05.1 draws
- Settings and secrets an app declares reach it the same way, with an environment's `set` rows applied, and a plan refuses a missing secret by name
- Categories left out of every app and every environment create nothing

Tool configuration is output of the engine. Aspire emits `docker-compose.yaml` from its app model as a publish artifact, and no person writes that file [05]. Generated YAML, INI, or XML that code never reads back satisfies a no-YAML requirement, and hand-written YAML that code parses does not.

## [06]-[CATALOG]

Capabilities divide by who asks for them. An app requests a share of some, and an environment holds others for every app:

| [INDEX] | [CAPABILITY]          | [ASKED_BY]  | [DEFAULT]            | [SHARE]            | [RUNS_AS]         |
| :-----: | :-------------------- | :---------- | :------------------- | :----------------- | :---------------- |
|  [01]   | Relational database   | App         | PostgreSQL           | Database and roles | Server            |
|  [02]   | Embedded database     | App         | SQLite               | File on a volume   | Library in app    |
|  [03]   | Embedded analytics    | App         | DuckDB               | File or memory     | Library in app    |
|  [04]   | Analytical database   | App         | ClickHouse           | Database and user  | Server            |
|  [05]   | Object storage        | App         | S3 interface         | Bucket and key     | Server or vendor  |
|  [06]   | Cache                 | App         | Valkey               | Key prefix         | Server or vendor  |
|  [07]   | Queue or stream       | App         | None until requested | Topic              | Server or vendor  |
|  [08]   | Reverse proxy and TLS | Environment | Nginx or Traefik     | Route per app      | Server or vendor  |
|  [09]   | Identity              | Environment | Forward auth         | Policy per app     | Server or vendor  |
|  [10]   | Telemetry             | Environment | OTLP collector       | Endpoint for all   | Server or vendor  |
|  [11]   | Backup                | Environment | Object storage       | Path per instance  | Vendor or machine |
|  [12]   | Secrets               | Account     | Secret store         | Named values       | Vendor            |
|  [13]   | DNS                   | Account     | Zone                 | Records per route  | Vendor            |

Placement of products that prompt category questions:
- PostgreSQL is sole default of its category, and a document or key-value store is a separate category that stays empty until an app requests it
- DuckDB belongs beside SQLite, not beside PostgreSQL or ClickHouse: it runs inside its host process and targets analytical queries [27]
- Embedded databases have no instance, and their catalog members supply a volume and a backup path alone
- ClickHouse is a server for analytical queries, and one use of it is storage behind telemetry
- Metrics, logs, and traces are one capability an environment holds, and apps reach it through one OTLP endpoint
- Telemetry storage engines are internal to a form of that capability
- Victoria is an alternative storage for telemetry: Pigsty builds its monitoring on Victoria with Grafana [12]
- Backup is no app request: each stateful member states how it backs up, and `backup` of an environment states where
- Domains, DNS, and machines are infrastructure that parts and apps stand on

Nginx belongs to row [08], and it defines neither a machine nor a site:
- Nginx is an HTTP web server, reverse proxy, content cache, load balancer, and TCP/UDP proxy [31]
- Its category is reverse proxy: an instance receives public traffic, ends TLS, and forwards each request to an app
- Under `'machine'` each machine runs one instance on ports 80 and 443 for apps placed there, and each route name is a DNS record that points at that machine
- Under `'cluster'` one Gateway API implementation serves an environment, Traefik through its provider [49] and nginx through NGINX Gateway Fabric [48]
- Nginx and Traefik are members of that row, Caddy holds it in Uncloud [17], and a vendor proxy in front of a machine is its hosted form
- Sites are shares of that instance, as databases are shares of a server: Score names one `route` on a shared Nginx instance [02]
- App rows state no proxy configuration: an app with one process that has a port, under an account with one zone, yields its route, certificate, and DNS record
- Every other route is a `route(zone, target, { host, path })` row of an environment, and it takes a zone value
- Routes are plain values (hostname, port, health path, access policy), and each member writes them in its own form
- Machines are capacity under that instance, and replacing Nginx with another member changes one catalog member and no app row
- Static sites are apps: an app built from a folder of files yields a file-server container every member routes to as an app
- Response caching starts when `responseCache` is passed to a member of an environment, and no value means no caching
- A response cache stated per app is question [08] of `SHAPE.md` section 10
- One member is built first, and the second follows at step [07] of `ARCHITECTURE.md` section 08
- Load balancing is a setting of a reverse proxy member, never a separate row an app requests

Members differ in mechanism alone, and each row below is written once in its member:

| [INDEX] | [CONCERN]      | [NGINX]                           | [TRAEFIK]                              | [SOURCE]  |
| :-----: | :------------- | :-------------------------------- | :------------------------------------- | :-------- |
|  [01]   | Route source   | Generated `server` block, reload  | Container labels, read without restart | [31] [53] |
|  [02]   | Certificates   | `ngx_http_acme_module`, HTTP-01   | ACME resolver, TLS challenge           | [46] [53] |
|  [03]   | Forward auth   | `auth_request` subrequest         | `forwardauth` middleware               | [47] [53] |
|  [04]   | Response cache | `proxy_cache` of its proxy module | Souin plugin, configured by labels     | [31] [50] |
|  [05]   | Static files   | File-server container             | File-server container, none built in   | [52]      |
|  [06]   | Cluster form   | NGINX Gateway Fabric              | Kubernetes Gateway provider            | [48] [49] |

Traefik's own HTTP cache middleware is part of Traefik Enterprise [51].

Concerns a reverse proxy member fixes, each seen in Traefik as one project runs it [53], whose values are evidence and never defaults:

| [INDEX] | [CONCERN]    | [PRESET]                                                                        |
| :-----: | :----------- | :------------------------------------------------------------------------------ |
|  [01]   | Entrypoints  | Ports 80 and 443, HTTP redirected to HTTPS                                      |
|  [02]   | Certificates | ACME on machines with a public address, account and keys on a kept volume       |
|  [03]   | Exposure     | Containers routed only when a route value names them                            |
|  [04]   | Timeouts     | Read timeout with a default of its member, raised by one value for long uploads |
|  [05]   | Health       | Ping check of the proxy, health path per route                                  |
|  [06]   | Access       | Forward auth chain that strips identity headers a client sends, then checks     |
|  [07]   | DNS          | One record per route, pointing at its machine                                   |

Row [06] keeps a client from setting `Remote-User` itself and passing as a signed-in user.

`responseCache` holds HTTP response caching as a plain object (`{ ttl }`), and a reverse proxy accepts it under every member:
- `ttl` is its drawn field, and what is cached (methods, paths), cache key, purge, and storage are defaults this product holds
- Identical behavior under every member is owed as proof [13] of `ARCHITECTURE.md` section 09, since Traefik's side rests on a plugin that section 16 lists as unverified
- Storage is memory or disk of a reverse proxy instance, or a key prefix on a cache member (Valkey), which machines share and restarts keep
- Apps read and write key-value data through their own cache share, and no app code reads an HTTP cache

Redis belongs to row [06], and it is set at each level with one meaning per level:
- Redis is a product, and its category is cache: a data structure server serving key-value workloads over a network [41]
- Valkey is that row's default member, forked from Redis before Redis changed license [41]
- Catalog level states its category once: interface (Redis protocol), members, memory limit, eviction, and persistence
- Environment level states which form serves it and where, by `hosting` or by one value under `forms`
- App level states one row (`cache: cache()`) and receives an address, a credential, and a key prefix
- That row is identical for self-hosted and hosted forms, and no field of it exists for one side alone
- Hosted counterpart is any vendor service that speaks its protocol, reached by `hosting` or by one value under `forms`
- Durable key-value data (sessions, locks, job state) is a separate request with backup, since eviction and durability conflict in one instance

Rows with one member need no selection, and rows with a default need none either. A consumer selects only by naming another member or another form in an environment.

Members enter a category by one rule, which keeps each default replaceable:
- Each category holds one default and any count of alternatives, each written once against its category's interface
- Entry needs an open license, a release inside one year, its category's common interface, and a stated backup path
- Each member states which scheduling choices of section 07 it has a form for, and whether it runs on one machine, many, or both
- Each member states options, forms, resources, share, outputs, backup, and upgrade, as `ARCHITECTURE.md` section 06 lists
- Defaults change by one edited line of the catalog, and no app or environment row changes with it
- Members with an archived repository leave their category
- A consumer adds a member the catalog lacks by composing one from containers, without the upgrade and backup logic shipped members hold

Object storage shows why that rule exists. MinIO's repository is archived, and its README states it is no longer maintained [35]:

| [INDEX] | [MEMBER]  | [LICENSE]  | [NEWEST_RELEASE]     | [STATED_SCOPE]                                            | [SOURCE] |
| :-----: | :-------- | :--------- | :------------------- | :-------------------------------------------------------- | :------- |
|  [01]   | RustFS    | Apache-2.0 | `1.0.5`, 2026-11-10  | Single node and distributed modes, lifecycle, replication | [33]     |
|  [02]   | Garage    | AGPL-3.0   | Tag `v2.5.0`         | Clusters of nodes at separate sites, small to medium size | [32]     |
|  [03]   | SeaweedFS | Apache-2.0 | `4.53`, 2026-11-08   | One binary serving S3, POSIX files, and S3 Tables         | [34]     |
|  [04]   | MinIO     | AGPL-3.0   | 2025-10-16, archived | Unmaintained                                              | [35]     |

Garage is an S3-compatible object store built for self-hosting across machines at different sites [32]. Choosing a default among members is measurement against entry criteria on a target machine, from candidates of `research/backend-map.md`, and open question [01] of `BRIEF.md` holds it for every category.

Contents a catalog member fixes for PostgreSQL, as an example of everything set once:

| [INDEX] | [CONCERN]  | [PRESET]                                                                     |
| :-----: | :--------- | :--------------------------------------------------------------------------- |
|  [01]   | Version    | Newest release the catalog names, with a major held until a writer states it |
|  [02]   | Extensions | Named set available, each app row enables members by name                    |
|  [03]   | Transport  | Unix socket on one machine, TLS across machines, vendor TLS when hosted      |
|  [04]   | Pooling    | Pooler in front of every runtime connection                                  |
|  [05]   | Roles      | Migrator owns schema, runtime holds data privileges alone                    |
|  [06]   | Tuning     | Memory settings computed from machine size                                   |
|  [07]   | Backup     | Continuous archive and scheduled base backup to environment target           |
|  [08]   | Telemetry  | Statement statistics and slow-plan logging on                                |

Evidence that such a member is an existing product class:
- Pigsty packages PostgreSQL with 575 extensions, pooling, point-in-time recovery, and monitoring preset [12]
- CloudNativePG mounts each extension as its own image, a catalog holds image references, and a cluster enables an extension by name [11]
- NixOS takes `services.postgresql.extensions` as a list of names and builds a matching server package with no Dockerfile [08]

Version policy is newest by default, and consumer code names no version. Newest is the release that the catalog of an installed release of this product names, so a part rises when a project raises this product, and resolving needs no network. Minor releases are taken with it. A major release of a part that stores data is an operation this product runs: a PostgreSQL major upgrade needs a dump and reload or `pg_upgrade`, since data directory format changes between majors [24]. Each stateful member for that reason states how its stored data is converted, and the engine runs that conversion. A major release of a part that stores data is held until a writer states it. Whether the catalog may name a prerelease of a part that stores data is question [03] of `BRIEF.md` section 11. NixOS sets its major explicitly and never floats it [08], which is what held means here.

No consumer writes a build file: the engine generates a Dockerfile in memory and sends it through Docker's build API, which decision [06] of section 15 allows as it does every generated tool file. Images with no hand-written build file have precedent in each route: packages composed by name in Nix [08], extension images mounted beside an unchanged base image [11], and containers built through an API in code [13].

## [07]-[DOCKER_AND_SCHEDULING]

Tools that run containers sit at separate levels, and each level has its own chooser:

| [INDEX] | [TOOL]        | [IS]                                                   | [LEVEL]                | [CHOSEN_BY]       | [SOURCE] |
| :-----: | :------------ | :----------------------------------------------------- | :--------------------- | :---------------- | :------- |
|  [01]   | Docker Engine | Daemon `dockerd`, its API, and client `docker`         | Machine baseline       | Fixed             | [40]     |
|  [02]   | Colima        | Virtual machine on a Mac running Docker by default     | Developer computer     | Operating system  | [36]     |
|  [03]   | Kubernetes    | Platform managing containerized workloads across nodes | Environment scheduling | Environment field | [37]     |
|  [04]   | K3s           | Kubernetes distribution in one binary                  | Environment scheduling | Environment field | [38]     |

Docker is the one container engine. Its client reaches a daemon through an endpoint, and a context holds everything one client needs to manage one daemon [40]. An operating system decides only where that daemon runs and which endpoint reaches it:

| [INDEX] | [COMPUTER]       | [DAEMON_RUNS]                        | [ENDPOINT]                         |
| :-----: | :--------------- | :----------------------------------- | :--------------------------------- |
|  [01]   | Linux            | On that computer                     | `unix:///var/run/docker.sock` [40] |
|  [02]   | Mac              | Inside Colima's virtual machine [36] | Socket of that virtual machine     |
|  [03]   | Deployed machine | On that machine                      | One context per machine [40]       |

Developer computers are Macs and Linux computers, and every machine is Linux. Row [02] of both tables is for that reason never a setting of a backend. On a Mac this product installs, configures, and runs that guest system through Colima on first use. Colima's own defaults are 2 CPUs and 2 GiB memory, its default runtime is Docker, and a Docker client works after `colima start` with no further setup [36].

No Docker profile exists for a consumer to select. Differences divide by owner, and each owner states its part once:

| [INDEX] | [DIFFERENCE]                                                      | [OWNER]                                                    |
| :-----: | :---------------------------------------------------------------- | :--------------------------------------------------------- |
|  [01]   | Endpoint of a daemon                                              | Derived from this computer or a machine row                |
|  [02]   | Size, mounts, and ports of a guest system, and when Docker starts | `docker` of `local`, with defaults                         |
|  [03]   | Daemon settings of a deployed machine                             | Machine baseline this product writes                       |
|  [04]   | Logging, restart, health, stop, and limits                        | Container defaults of this product, changed through `keep` |
|  [05]   | Image, values, and departures from a default                      | Consumer                                                   |

Consequences for a declared container:
- Consumers pass an image and values, and receive every default of rows [03] and [04] without stating one
- The engine derives each endpoint from this computer or from a machine in state, and no consumer names a socket
- Defaults hold features every endpoint supports, and a feature one guest system lacks fails planning with that system named
- One container declaration runs unchanged on Linux, under Colima, and on a deployed machine
- Each machine row yields one endpoint in state, and this computer is the one implied machine of `local`, an environment every backend has

What a machine holds under `'machine'` is a fixed baseline, and nothing else is managed on its host:
- Docker Engine, the join to the account's private network, the product's `tend` job of section 08.5, and daemon units this product writes
- One converge path over SSH brings a rented and an owned machine to that baseline, so it rises with each release of this product
- Cloud-init of a rented machine installs the access key alone
- No general package or file management exists: a thing beyond the baseline is a container or a declared daemon
- A machine is in one environment: one reverse proxy instance holds its ports 80 and 443, and a daemon's name carries one environment

Cluster or not is one field of an environment, `scheduling`:
- `'machine'`: each machine runs Docker Engine, an environment places each instance on one machine, and no scheduler moves it
- `'cluster'`: machines join as nodes, and a scheduler places, restarts, and replaces containers [37]

Rules that keep scheduling choices from mixing:
- Scheduling is stated once per environment, never per machine, instance, or app
- Self-hosted forms exist per scheduling choice: PostgreSQL is a container with a pooler under `'machine'` and an operator-managed cluster under `'cluster'` [11]
- Hosted forms ignore scheduling
- Choice of form reads category, then `hosting`, then `scheduling`
- Machines take their baseline from scheduling: Docker Engine under `'machine'`, node software under `'cluster'`
- App rows are identical under both values, and an option that needs a scheduler (replicas spread across machines) fails planning under `'machine'`
- One environment holds one scheduling choice, and separate environments can differ
- `'cluster'` over one machine is valid: K3s runs every control plane component in one process [38]
- Nodes under `'cluster'` take a container runtime from their distribution, as K3s packages containerd [38], and no Docker row applies to them
- `local` is `'machine'` on a developer computer, with its daemon and endpoint derived from that computer's operating system
- An app process and a container under `'cluster'` are workloads, and each carries the `keep` value it carries under `'machine'`
- A daemon's `scope`, `user`, `start: 'login'`, and `binary` are refused under `'cluster'`, and its remaining fields map to workload settings
- `on` and `place` name a machine under `'machine'`, and what they mean under `'cluster'` is question [10] of `SHAPE.md` section 10
- `machine` names a kind and a value of `scheduling`, the single accepted double use that `SHAPE.md` section 02 states

Kubernetes for that reason sits beside no other part of a backend. It is neither a part nor a machine: it is how an environment runs every self-hosted thing, stated once and read by each catalog member. Writers of app rows never see it.

Precedent for one field with identical app rows: Score generates Compose files or Kubernetes manifests from one workload file [02], Aspire calls its target a compute environment and requires explicit binding when one model holds more than one [05], and a Radius environment names its namespace or cluster [01].

## [08]-[DAEMONS_AND_KEEP]

Two concepts take two words. A daemon is a kind: a program that a host's own supervisor runs directly. Keep is a value: how any continuously running thing is kept. `SHAPE.md` section 03.4 draws both.

### [08.1]-[SUPERVISORS]

Each level has its own supervisor:

| [INDEX] | [LEVEL]        | [SUPERVISOR]         | [KEEPS_RUNNING]                              | [SOURCE] |
| :-----: | :------------- | :------------------- | :------------------------------------------- | :------- |
|  [01]   | Mac            | `launchd`            | Agent per logged-in user, daemon per system  | [42]     |
|  [02]   | Linux computer | `systemd`            | Service unit                                 | [43]     |
|  [03]   | Machine        | `systemd`            | Service unit, Docker's daemon among them     | [43]     |
|  [04]   | Docker Engine  | Docker's daemon      | Container, by restart policy                 | [44]     |
|  [05]   | Cluster        | Workload controllers | Pods of a Deployment, StatefulSet, DaemonSet | [45]     |

What each source states:
- `launchd` starts daemons on demand, continuously, or at timed intervals, and an agent runs only while its user is logged in [42]
- Service units of `systemd` describe a process systemd controls and supervises, and `Restart=` states whether it restarts after exit [43]
- Docker restarts a container by policy (`no`, `on-failure`, `always`, `unless-stopped`) and advises against process managers for containers [44]
- Kubernetes controllers keep a stated count of pods running, and a DaemonSet runs one pod on every matching node [45]

Supervisors nest. On a machine `systemd` keeps Docker's daemon running and that daemon keeps containers running, and on a Mac `launchd` keeps a guest system running that holds both.

Which supervisor runs a program separates a daemon from a container:
- A program that `launchd` or `systemd` runs directly is a daemon, and a program that Docker runs is a container
- A part stays a part under either: its form decides its supervisor
- App and worker processes are containers with `keep`, never daemons inside containers
- Under `scheduling: 'cluster'` a workload controller runs what Docker runs on a machine: an app process and a container are workloads with that same `keep` value
- A worker on a bare host with no Docker is a daemon whose `command` is the program that calls `run(...)`, and neither side knows the other
- The product's own host programs (Docker or Colima, `tend`, the network client) are daemons it declares for itself
- Daemons are declared in an environment only, `local` or a named one
- `local` is an environment whose one implied machine is this computer, and no machine value stands for it
- `daemon` is an import of the declaring package, and it needs a root, since the backend name marks whose a daemon is
- A declared daemon is stable: no lifetime applies to it, and it ends when its row is removed

### [08.2]-[KEEP]

`keep` is a field of a daemon, a container, and an app process. On a part it applies to a self-hosted container form alone, and on a hosted or embedded form it is refused:

| [INDEX] | [FIELD]    | [VALUES]                                                        | [DEFAULT]                                   | [LAUNCHD]                                                  | [SYSTEMD]                        | [DOCKER]                             | [CLUSTER]           | [WHERE_NOT_HONORED]                                                                                                   |
| :-----: | :--------- | :-------------------------------------------------------------- | :------------------------------------------ | :--------------------------------------------------------- | :------------------------------- | :----------------------------------- | :------------------ | :-------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `start`    | `'boot'`, `'login'`, `'manual'`                                 | `'login'` on `local`, `'boot'` on a machine | `RunAtLoad`                                                | `WantedBy=`                      | With Docker's daemon                 | On apply            | `'boot'` under user scope: lingering on Linux, refused on a Mac. `'login'` on a container or under a cluster: refused |
|  [02]   | `restart`  | `'never'`, `'on-failure'`, `'always'`                           | `'on-failure'`                              | `KeepAlive` absent, `{ SuccessfulExit: false }`, or `true` | `Restart=`                       | `no`, `on-failure`, `unless-stopped` | Workload controller | Nowhere                                                                                                               |
|  [03]   | `attempts` | A count, or `'unlimited'`                                       | `'unlimited'`                               | None, a 10 second `ThrottleInterval` alone                 | `StartLimitBurst=`               | `on-failure:N` alone                 | Unread, section 16  | A count on a Mac: refused. A count with `'always'` on a container: refused                                            |
|  [04]   | `ready`    | `{ http }`, `{ tcp }`, `{ exec }`, or `'notify'`, with `within` | Ready once started                          | None                                                       | `Type=notify` for `'notify'`     | Health check                         | Probe               | `'notify'` off systemd: refused                                                                                       |
|  [05]   | `stop`     | `{ signal, within }`                                            | `TERM`, 10 seconds                          | `ExitTimeOut`, `TERM` then `KILL` alone                    | `KillSignal=`, `TimeoutStopSec=` | Stop signal and timeout              | Termination period  | A signal other than `TERM` on a Mac: refused                                                                          |

- A value a supervisor cannot honor is refused at planning, with field, value, and supervisor named
- Under `scheduling: 'cluster'` the cluster driver reads `keep` into workload settings
- Backoff is no field, and it differs per supervisor: a flat 10 seconds under launchd [54], `RestartSteps=` and `RestartMaxDelaySec=` under systemd, and doubling from 100 milliseconds to one minute under Docker [56]
- `ready` is a start gate that the engine polls at apply
- Continuous liveness probes are not offered: of these supervisors a workload controller alone restarts a thing on a failed probe, and the engine is no resident watcher
- Sockets handed over by a supervisor are not offered: launchd and systemd pass them by different protocols a program must implement
- A unit of systemd that reaches its start limit is not restarted, and lingering starts a user's manager at boot [59]
- Docker's own setting is `docker: { start: 'login' }` of `local`, and with no value the engine starts Docker on first use

Things that run continuously take `keep` with defaults that fit them:

| [INDEX] | [KEPT_THING]                              | [DEFAULT_START]                     | [DEFAULT_RESTART] | [CONSUMER_PASSES]                    |
| :-----: | :---------------------------------------- | :---------------------------------- | :---------------- | :----------------------------------- |
|  [01]   | Declared daemon                           | Login on `local`, boot on a machine | On failure        | Its `command`                        |
|  [02]   | Docker on a Mac                           | By the engine, on first use         | On failure        | Size of guest system, start at login |
|  [03]   | Docker Engine on Linux                    | Boot                                | Always            | Nothing                              |
|  [04]   | Part instance, self-hosted in a container | With Docker's daemon                | Always            | Stop time limit of a slow store      |
|  [05]   | App process                               | With Docker's daemon                | Always            | Nothing                              |
|  [06]   | Worker process                            | With Docker's daemon                | Always            | Stop time limit for work in progress |
|  [07]   | Reconcile agent, under pull               | Boot                                | Always            | Poll interval                        |
|  [08]   | Sandbox                                   | Manual                              | Never             | Lifetime                             |

### [08.3]-[DAEMON_FIELDS]

Fields of a daemon beside `keep`, and what each becomes under its supervisor:

| [INDEX] | [FIELD]          | [VALUES]                         | [DEFAULT]                                    | [LAUNCHD]                                               | [SYSTEMD]                                         | [WHERE_NOT_HONORED]                                              |
| :-----: | :--------------- | :------------------------------- | :------------------------------------------- | :------------------------------------------------------ | :------------------------------------------------ | :--------------------------------------------------------------- |
|  [01]   | `command`        | Program and its arguments        | Required                                     | `ProgramArguments`                                      | `ExecStart=`                                      | Nowhere: its program is resolved to an absolute path at planning |
|  [02]   | `binary`         | Present, or `file(...)`          | Present on the host                          | Uploaded to the product's folder                        | Uploaded to the product's folder                  | Stated under a cluster: refused                                  |
|  [03]   | `scope`          | `'user'`, `'system'`             | `'user'` on `local`, `'system'` on a machine | `~/Library/LaunchAgents` or `/Library/LaunchDaemons`    | `~/.config/systemd/user` or `/etc/systemd/system` | Stated under a cluster: refused                                  |
|  [04]   | `env`, `secrets` | A map, and references to secrets | None                                         | `EnvironmentVariables`, in a property list of mode 0600 | `EnvironmentFile=` of mode 0600                   | Nowhere                                                          |
|  [05]   | `cwd`            | A path                           | The product's folder                         | `WorkingDirectory`                                      | `WorkingDirectory=`                               | Nowhere                                                          |
|  [06]   | `user`           | A name                           | Invoking user, or root                       | `UserName`, system scope alone                          | `User=`, system scope alone                       | Under user scope, or stated under a cluster: refused             |
|  [07]   | `limits`         | `{ memory, cpus, files }`        | None                                         | Resource limits alone                                   | `MemoryMax=`, `CPUQuota=`, `LimitNOFILE=`         | `memory` and `cpus` on a Mac: refused                            |
|  [08]   | `after`          | Daemon values                    | None                                         | None                                                    | `After=` with `Wants=`                            | On a Mac: refused                                                |
|  [09]   | `logs`           | `{ max }`, a size                | 50 MB                                        | `StandardOutPath`, with no rotation                     | Journal                                           | On a Mac `tend` rotates                                          |
|  [10]   | `on`             | Machine value                    | `on` of its environment                      | None                                                    | None                                              | Nowhere                                                          |

- A container takes `command` and `on` with the same meaning, and its logs take Docker's size options
- `binary` is present or uploaded, and no package of a distribution is installed for a daemon
- `launchd` has no dependency model and ignores `UserName` for agents [54]
- Under `scheduling: 'cluster'` the cluster driver reads every field of a daemon that is not refused there into workload settings, and `logs` into node log settings

Rules for a consumer:
- Consumers state values of those fields and never name a supervisor, a unit file, or a property list
- Every field but `command` has a default, and a daemon declared with `command` alone is complete
- Supervisor files are generated output, as decision [06] of section 15 states for every tool file
- Project-specific choices are values (start at login, size, time limits), and every mechanism is written once
- Cells of both tables that rest on no page read are listed in section 16

### [08.4]-[ENGINE]

What the engine does for every daemon, with no field to configure it:

| [INDEX] | [CONCERN]             | [ENGINE_DOES]                                                                                              |
| :-----: | :-------------------- | :--------------------------------------------------------------------------------------------------------- |
|  [01]   | Identity              | Names each daemon `zirbana.<backend>.<environment>.<name>`, as launchd label and as unit name              |
|  [02]   | Removal               | Lists files by that prefix, then boots out or disables and deletes each one no row wants                   |
|  [03]   | Drift                 | Renders the wanted file and compares its bytes with disk                                                   |
|  [04]   | Loaded against wanted | Carries a hash of a spec as an environment variable of a daemon and as a label of a container              |
|  [05]   | Update                | `bootout` then `bootstrap` on launchd, and `daemon-reload` then restart on systemd                         |
|  [06]   | Own jobs              | Installs a versioned copy of itself in its own folder, since a unit cannot point into a project's packages |
|  [07]   | Files                 | Writes property lists and units itself, as `ARCHITECTURE.md` section 02.2 states                           |

- Any change converges by restart, and update behavior is no field
- Docker changes restart policy and resources of a container in place and recreates it for anything else [58]
- Status of a unit comes from systemd's own properties, and a status source on launchd is owed as a trial of section 16, since output of `launchctl print` is no stable interface [55]

### [08.5]-[TEND]

`tend` is one timer job per host, owned by this product:
- It sweeps expiry of containers, as section 10 states
- It rotates logs of daemons on a Mac, where launchd writes a file and rotates nothing
- It is a daemon the product declares for itself, on this computer and in the baseline of each machine
- It is why no resident agent is needed for expiry on a computer that no scheduled run reaches

## [09]-[WORKERS]

Worker names separate things, and none is a catalog category:
- Worker process is a process type of an app: twelve-factor gives HTTP requests to a web process and background tasks to a worker process [39]
- Vendor function platforms (Cloudflare Workers) are hosted compute environments, and running a worker on one is outside the first spec
- The worker library is for self-hosted backends and for general worker creation in any program
- A worker is background work of any program, written as app code against the worker library, and no app requests one as a part

The worker builder is neutral and knows nothing of infrastructure. `SHAPE.md` section 05 draws it, its fields, its sources, and where a worker runs, and `ARCHITECTURE.md` section 05 states its shared core and the runtimes that core reaches.

What each source needs and promises as a process of an app:

| [INDEX] | [SOURCE]   | [NEEDS]                                                | [PROMISES]                                                                                    |
| :-----: | :--------- | :----------------------------------------------------- | :-------------------------------------------------------------------------------------------- |
|  [01]   | `queue`    | Queue share under `needs`                              | At least once, no ordering, a lease renewed while a handler runs, a dead place after attempts |
|  [02]   | `stream`   | Stream share under `needs`                             | Replay from a position, and order for one reader per stream                                   |
|  [03]   | `schedule` | Timer in that process, and a lock store under replicas | Refusal at process start, by name, when replicated with no lock store                         |
|  [04]   | `request`  | A port of its own on its process row                   | A listener apart from the app's server                                                        |
|  [05]   | `memory`   | Nothing beyond that process                            | Work with no broker                                                                           |

- `concurrency` above one on a `stream` source is refused, since a stream read by a group of consumers spreads its entries across them
- `timeout` is cooperative: it reaches a handler through its language's own cancellation
- An option a member cannot honor is refused by name
- Replicas of one process share one lock store for a `schedule` source, a `queue` lease is per message, and a `stream` allows one reader per stream
- Those rules are what make a worker correct under replicas, on a machine and in a cluster alike
- `research/packaging-and-workers.md` records what each store means for a lease, for ordering, and for a dead place

How a worker meets a backend, with neither side knowing the other's logic:
- A process row of an app states that a process exists, since nothing else tells a machine to start it
- Needs of an app are shared by every process of that app
- Image, restart policy, credentials, telemetry endpoint, and queue address are derived, and no row states them
- Nothing about a worker's schedule or queue reaches a deploy: a worker process is long-running, and its sources run inside it
- A process with no port is replaced by stopping it and then starting its successor, so one copy holds a schedule
- A path inside one port is app code, and a path that splits one host name across processes is a declared route
- The library's link to a backend is plain data: what an app's accessor returns, or an address
- Sending is part of the library, and a process that only sends also loads its native core

Redis is no requirement of a worker. A `queue` source needs a member of row [07] of section 06, and PostgreSQL, a cache member with durable delivery, or a vendor queue can each answer it.

Encore shows declared sources in production: an app declares Pub/Sub topics and cron jobs in code, runs them in memory locally, and gets vendor queues when deployed [06].

## [10]-[LIFETIMES]

Lifetime states when a thing stops existing, and it has three values:
- Ephemeral: removed when it stops or when its caller is gone
- Expiring: removed after a stated time, which a stated condition (activity) can renew
- Stable: removed by a stated act of a person alone

Lifetime belongs to an instance, never to a category. One catalog member serves every row below:

| [INDEX] | [KIND]           | [LIFETIME]           | [CREATED_BY]       | [ENDS_WHEN]               | [DATA]                 | [STATE_UNIT]        |
| :-----: | :--------------- | :------------------- | :----------------- | :------------------------ | :--------------------- | :------------------ |
|  [01]   | Account resource | Stable               | Reconcile          | Never, removal is refused | Protected              | Account             |
|  [02]   | Machine          | Stable               | Reconcile          | Row removed and retired   | On volumes and backups | One per machine     |
|  [03]   | Part instance    | Stable               | Reconcile          | Row marked retired        | Outlives versions      | One per environment |
|  [04]   | App release      | Stable               | Reconcile on merge | Next release replaces it  | In its shares          | One per app         |
|  [05]   | Sandbox          | Expiring, or stable  | One command        | Stated time, or by hand   | Disposable             | None of a backend   |
|  [06]   | Development part | Ephemeral, or stable | `up`               | Session end, or kept      | Disposable             | None                |
|  [07]   | Fixture          | Ephemeral            | Test process       | Scope end, or caller gone | None                   | None                |

Reasons for each boundary:
- State units follow lifetimes, since a plan for one unit cannot destroy things of another
- Removing a stateful row never deletes data: removal marks an instance retired, and deletion is a separate stated act
- Rows [05] to [07] never enter a state unit of a backend, which keeps a failed test or closed editor from changing one
- Aspire names two lifetimes for row [06]: session ends with its host process, persistent survives it and is recreated when configuration changes [05]

Row [05] is a container made on a whim, designed as follows:
- One command takes a part value or an image, and returns connection values
- It sits outside every environment, and labels on its container are its record
- Its lifetime is expiring by default and stable where stated
- Where it runs is question [09] of section 15, and what counts as activity that renews it is question [10]
- No sandbox receives production credentials or a share of a production instance
- Sandboxes for installing tools are system containers or virtual machines, and a sandbox of one part is an application container [15]

Where expiry is kept, for every container with a lifetime:
- Policy and first deadline are labels, which Docker fixes for the life of a container [57]
- A renewed deadline is one marked file per thing, on the host that runs it
- A lost file falls back to the label, so a loss fails toward removal
- `tend` of section 08.5 sweeps each host and removes what has expired
- Lifetimes apply to containers, and a declared daemon has none

Existing forms of each part: Coder creates workspaces from templates and stops or deletes idle ones [14], Incus deletes an ephemeral instance when it stops [15], and Pulumi destroys a stack at a stated time [20]. Dormancy deletion in Coder and time-to-live stacks in Pulumi are paid features [14] [20], which leaves expiry to a sweep of this product.

## [11]-[TESTS]

Rules for fixtures:
- Fixtures are ephemeral: the engine starts one for a scope of test code and removes it at that scope's end, and no state unit knows it
- A killed test process leaves nothing, since an ephemeral thing ends when the engine loses its caller
- A fixture is the part value an app declares, started from that member's catalog image with its extensions and settings
- An app's accessor file also names its fixtures by `needs` key, so a test in any language starts one with no declaring code
- Tests never reach a development or deployed instance
- Test dependencies enter a project with their first importing test

Choice by what a test needs:

| [INDEX] | [TEST_NEEDS]                             | [USES]                                          |
| :-----: | :--------------------------------------- | :---------------------------------------------- |
|  [01]   | Logic alone                              | No fixture                                      |
|  [02]   | SQL with no extension or server behavior | In-process engine                               |
|  [03]   | Database on a production-like server     | One server per run, one fresh database per test |
|  [04]   | Control of a server process              | One container per test                          |

Evidence per row:
- Row [02]: PGlite is PostgreSQL compiled to WASM inside a client library, started and discarded per test [26]
- Row [03]: Encore creates separate test databases with `fsync` off and in-memory files [06]
- Row [03]: Testcontainers restores a PostgreSQL snapshot between tests [19]
- Row [03]: Aspire starts its whole app model for a test on random ports and removes it on dispose [05]
- Row [04]: tests that pause a server or cut its network need a container no other test shares

Testcontainers proves rows [03] and [04] as a library: containers are declared in test code, and a reaper container removes leftovers [19]. It is one library and one reaper per language, and here the engine does that work once for every language, so no second container library enters a project. GitHub service containers fail the requirements: they are workflow YAML, need a Linux runner, and exist in CI alone [25].

## [12]-[RECONCILIATION]

OpenGitOps states four properties: desired state is declarative, versioned and immutable, pulled automatically, and continuously reconciled [23].

Path from a declaration to reality:
1. Pull requests change rows, and CI plans every affected state unit, posts each plan, and fails where a committed accessor file is stale
2. Merge to a main branch plans those units again and applies each in dependency order: account, machines, environments, apps
3. Scheduled runs plan every unit and report drift, and `tend` on each host removes expired things
4. A failed apply stops its unit where it failed and fails its run, and the next plan reads what exists

No person types a deploy command on that path. Pulumi offers scheduled drift detection with remediation as a paid feature [20], and here a scheduled plan of the engine does that work.

Drivers of the engine reconcile, and `ARCHITECTURE.md` section 02 states what each reaches and which record it keeps. Limits of what a scheduled plan sees:
- Drift is found in what a driver reads: labelled Docker objects, marked files and units on a machine, cluster objects, and vendor resources in state
- A thing made by hand beside those (a package, an unmarked file, an unlabelled container) is unseen
- A change on a machine stays until the next scheduled run, unless question [01] of section 15 settles on pull

One entry serves every caller. Local development, CI, and scheduled runs call the engine with an environment name, and nothing is done once in a workflow file, again in a shell script, and again in a build tool. A delivery workflow file in a consuming repository is generated output that no person edits, as decision [06] of section 15 states for every tool file. It is one GitHub Actions file that plans on a pull request and applies on a merge, in YAML because GitHub accepts no other form, and it is no workflow builder. What writes it and keeps it current is question [06] of `SHAPE.md` section 10.

Operations take a name and nothing else:

| [INDEX] | [OPERATION] | [INPUT]                           | [DERIVED_FROM_STATE]                                          |
| :-----: | :---------- | :-------------------------------- | :------------------------------------------------------------ |
|  [01]   | Connect     | Machine or instance name          | Address, user, key, host key, client program                  |
|  [02]   | Logs        | Machine, instance, app, or daemon | Log source and time range default                             |
|  [03]   | Exec        | Name and command                  | Same as connect                                               |
|  [04]   | Sandbox     | Part or image, lifetime           | Connection values, and a place by question [09] of section 15 |
|  [05]   | Plan        | Nothing or one unit name          | Affected units                                                |

Starting from nothing has an irreducible manual part:
- One person opens vendor accounts and creates one credential in each
- That person places each credential in one secret store, and names that store under `account`
- A backend with only `local` or owned machines needs nothing more: its stored state sits in files under that person's home
- Any other backend names one bucket under `account`, which that person creates, since no unit can create the store its own record sits in
- The root key of stored state lives in that secret store, or in a key file under home for `local`
- That person runs a first apply from their own computer, since no CI identity exists before it
- Bootstrap unit creates secret-store configs, repository settings, and CI identity from those credentials
- Reconciliation by CI takes every later change
- Bootstrap unit reads no value that it declares

Other systems carry such a step: nixos-anywhere needs SSH access to an existing machine [10], and Radius needs a Kubernetes cluster for its control plane [01].

Push and pull are both in use. CI pushing over a private network gives declarative, versioned, and scheduled reconciliation. Pull needs an agent on each machine: comin polls a Git repository from each NixOS machine and deploys a commit within 60 seconds [09]. Uncloud takes the opposite position and prefers imperative operations over reconciliation [17]. Question [01] of section 15 holds that choice.

## [13]-[PRIOR_SYSTEMS]

Search covered systems found by description through web search on 2026-11-12, then documentation of each row:

| [INDEX] | [SYSTEM]       | [PROVES]                                                      | [STOPS_AT]                               |
| :-----: | :------------- | :------------------------------------------------------------ | :--------------------------------------- |
|  [01]   | Radius         | Type as interface, recipe per environment                     | Kubernetes control plane, YAML and Bicep |
|  [02]   | Score          | Workload file with typed resource requests                    | YAML, generates files, applies nothing   |
|  [03]   | Crossplane     | Custom types over continuous reconciliation                   | Kubernetes, YAML                         |
|  [04]   | Humanitec      | Most specific definition wins per context                     | Vendor product                           |
|  [05]   | Aspire         | App model in C# or TypeScript for run, test, and deploy       | No machine or account level              |
|  [06]   | Encore         | Resources declared in app code, test databases                | Own framework, cloud through its service |
|  [07]   | SST            | Typed links from resource to runtime code                     | AWS and Cloudflare components            |
|  [08]   | NixOS          | Machine and services whole in code                            | Nix language, no vendor resources        |
|  [09]   | comin          | Pull reconciliation of machines from Git                      | NixOS and nix-darwin                     |
|  [10]   | nixos-anywhere | Unattended install over SSH                                   | Needs a reachable machine                |
|  [11]   | CloudNativePG  | Extensions by name from an image catalog                      | Kubernetes 1.33 or later, PostgreSQL 18  |
|  [12]   | Pigsty         | PostgreSQL distribution with presets                          | Ansible inventory, one capability        |
|  [13]   | Dagger         | Containers and services in code, values passed across modules | Pipeline lifetime                        |
|  [14]   | Coder          | Template once, instance per request, idle stop                | Development workspaces                   |
|  [15]   | Incus          | System container, application container, VM under one command | Imperative commands                      |
|  [16]   | Kamal          | Accessories on named machines                                 | YAML, accessories outside deploys        |
|  [17]   | Uncloud        | Machines joined without a control plane                       | Compose files, imperative by choice      |
|  [18]   | Dokploy        | Databases and apps on own machines                            | State in its database, dashboard first   |
|  [19]   | Testcontainers | Test-lifetime containers declared in test code                | Tests alone                              |
|  [20]   | Pulumi Cloud   | Scheduled drift runs, stacks with expiry                      | Paid tiers                               |

Nearest whole systems:
- Aspire with its Radius target joins an app model in code to recipes per environment, as a prototype that needs Kubernetes [05]
- NixOS with comin and nixos-anywhere covers machine, services, install, and reconciliation [08] [09] [10]
- NixOS lacks hosted forms, account resources, and app requests

Aspire states its own boundary: it is no cloud provider or production runtime [05]. Its Docker Compose target writes files and applies them with a container runtime where its CLI runs [05].

## [14]-[COSTS]

Costs of the unbuilt part, each with its evidence:
- Catalogs are maintained products: each member and form is code that follows upstream releases and runs major upgrades of stored data [24]
- Shared interfaces narrow to what every form offers, and a feature of one vendor has no place in a shared row
- Changed rows move no data: twelve-factor swapping concerns app code [21], and moving a database between forms or machines is a migration
- A changed placement or form moves no data unless a move is stated, and what a plan then does is question [06] of section 15
- Machines under `'machine'` have no scheduler, which leaves placement, restart, and replacement of a release to the engine
- One machine has no failover, and a major upgrade of a stateful part there stops that part while it runs
- Radius, Crossplane, and CloudNativePG stand on Kubernetes [01] [03] [11], and Score needs none and generates files without running them [02]
- Each scheduling choice an environment can state doubles self-hosted forms of every member, and each added member multiplies them again
- Machines to cluster moves every stateful instance, which is a data migration and no row edit
- One schema serves every language, and a changed shape is a change of that contract for every declaring package at once
- Companies selling infrastructure derived from code closed or stalled: Wing Cloud shut down in April 2025 [28]
- Klotho published its newest release on 2024-08-21 [29]
- Aspire and Encore published releases in November and October 2026 [05] [06]

Scope that keeps cost bounded: members a first consumer requests, one self-hosted form each until the last build step adds its cluster form, declaring in one language first, and a hosted form only where that consumer uses one.

## [15]-[DECISIONS]

Decisions of `BRIEF.md` section 10 govern. Decided for the model, each with its reason:

| [INDEX] | [DECISION]                                                                                                                | [REASON]                                                                                                                |
| :-----: | :------------------------------------------------------------------------------------------------------------------------ | :---------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Member, form, and instance are separate                                                                                   | Rows [01] to [04] of section 13 separate them                                                                           |
|  [02]   | Apps request shares, environments own instances                                                                           | Data outlives apps, shares isolate apps                                                                                 |
|  [03]   | One `hosting` choice per environment, `forms` per category                                                                | One choice stated once, most specific wins                                                                              |
|  [04]   | Lifetime sits on an instance                                                                                              | One member serves deploy, sandbox, session, and test                                                                    |
|  [05]   | Machine rows and every non-secret value sit in code                                                                       | Review, history, and types at edit time                                                                                 |
|  [06]   | Tool files are generated and never parsed                                                                                 | Code is source, files are output                                                                                        |
|  [07]   | Merge applies, schedule checks drift, no hand deploy                                                                      | Every GitOps property but pull, without an agent                                                                        |
|  [08]   | Fixtures are ephemeral, started by the engine from catalog images                                                         | Tested server equals deployed server                                                                                    |
|  [09]   | App rows stay beside each app                                                                                             | Adding an app edits its own file and one line at root                                                                   |
|  [10]   | Kinds join through fields that accept plain values                                                                        | No kind holds logic of another                                                                                          |
|  [11]   | Daemon is a kind a host's supervisor runs, and keep is one value for everything kept                                      | Two concepts take two words (council review, 2026-11-14)                                                                |
|  [12]   | Cache rows are identical for self-hosted and hosted                                                                       | App code makes no distinction between them                                                                              |
|  [13]   | An environment's `on` is its default machine, and an app process moves by a `place` row                                   | A choice sits at its highest level, and apps name no machine (council review, 2026-11-14)                               |
|  [14]   | A route takes a zone value, and is derived only for one process with a port under one zone                                | A derived route must have one reading (council review, 2026-11-14)                                                      |
|  [15]   | An app declares its settings and secrets, and an environment overrides them                                               | Values differ per environment, and secret values stay in the secret store (council review, 2026-11-14)                  |
|  [16]   | Connection values are `<KEY>_<PROPERTY>` variables, read through a generated accessor                                     | One variable cannot carry a bucket and its key, and a generated file serves every language (council review, 2026-11-14) |
|  [17]   | An unnamed request is private to its app, and a named one is shared by passing it                                         | Identity of a shared thing must survive in a document (council review, 2026-11-14)                                      |
|  [18]   | An app row states no instance class, and a second instance with `serves` is the dedicated one                             | Environments own instances (council review, 2026-11-14)                                                                 |
|  [19]   | Nothing of a worker's sources reaches a deploy                                                                            | A worker process is long-running, and one copy holds a schedule (council review, 2026-11-14)                            |
|  [20]   | Expiry sits in labels and one marked file per thing, swept by `tend`                                                      | Labels are fixed at creation, and a lost file fails toward removal (council review, 2026-11-14)                         |
|  [21]   | One store holds everything stored, generated credentials among them                                                       | One owner, one lock, and one key (council review, 2026-11-14)                                                           |
|  [22]   | A machine holds a fixed baseline, converged over SSH, and sits in one environment                                         | No configuration tool is written anew, and the baseline rises with each release (council review, 2026-11-14)            |
|  [23]   | A rented machine is created through its vendor's provider, and an owned one is reached by `ssh`                           | Decision [18] of `BRIEF.md`, and a machine is rented or owned (council review, 2026-11-14)                              |
|  [24]   | An image is built from a Dockerfile the engine generates in memory                                                        | Decision [06] allows every generated tool file (council review, 2026-11-14)                                             |
|  [25]   | Catalog members write backup and upgrade as procedures against a trait drivers implement                                  | Procedures stated as data need an interpreter (council review, 2026-11-14)                                              |
|  [26]   | `scheduling` is one field of an environment, `'machine'` or `'cluster'`, and each self-hosted member has a form per value | Adding a cluster to a model shaped without one is a refactor, and building its driver late is not (owner, 2026-11-14)   |

Open, each with what decides it:

| [INDEX] | [QUESTION]                                                                    | [OPTIONS]                                                                        | [DECIDED_BY]                                        |
| :-----: | :---------------------------------------------------------------------------- | :------------------------------------------------------------------------------- | :-------------------------------------------------- |
|  [01]   | Push or pull                                                                  | CI over private network, agent per machine                                       | Tolerance for drift between scheduled runs          |
|  [02]   | Sandbox form                                                                  | Application container, system container, VM                                      | Share of sandboxes that install tools               |
|  [03]   | Telemetry storage default                                                     | ClickHouse, Victoria                                                             | Measured memory on smallest machine                 |
|  [04]   | Local development parts                                                       | Ephemeral or stable lifetime by default                                          | Start time of stable instances                      |
|  [05]   | Self-hosted queue member                                                      | Cache member with durable delivery, database table, broker                       | First app with a `queue` source                     |
|  [06]   | Stateful instance whose machine or form changes with no move stated           | Plan refuses until a move is run, engine moves data by backup and restore        | Downtime a first consumer accepts for a move        |
|  [07]   | Replacing a release of an app process that has a port                         | New beside old with its route switched when ready, stop then start               | Trial under each reverse proxy member               |
|  [08]   | How an app image reaches a machine, with no dependence on the private network | Built on that machine's daemon, loaded over SSH, registry as an account resource | Build load a small machine bears                    |
|  [09]   | Where a sandbox runs                                                          | This computer, or a named machine                                                | Trial on a computer no scheduled run reaches        |
|  [10]   | What renews an expiring thing                                                 | Connection through the engine, traffic counters of its container, a stated act   | What Docker reports with no agent inside            |
|  [11]   | Docker on a Linux developer computer                                          | Installed by the engine from that distribution's packages, required present      | Whether an install as root is accepted on first use |

A process with no port is outside question [07]: it is replaced by stopping it and then starting its successor, as section 09 states.

## [16]-[UNVERIFIED]

Claims not held to a full read or a direct check:
- Unverified: whether a given machine vendor's Terraform provider creates and destroys machines, its provider reference decides it
- Unverified: whether extension images mount beside PostgreSQL on Docker Engine without Kubernetes, Docker's image mount reference decides it
- Unverified: whether a newer PostgreSQL 19 release exists than `19rc1`, eight Docker Hub tags were read [30] and postgresql.org's release list decides it
- Unverified: memory use of ClickHouse against Victoria on a small machine, a measurement on that machine decides question [03]
- Unverified: memory K3s needs on a small machine beside its workloads, a measurement on that machine decides it
- Unverified: whether Aspire's Docker Compose target applies to a remote machine, its Docker integration page decides it
- Unverified: absence of one system covering every level, which holds for rows of section 13 alone
- Unverified: what Humanitec runs on and how it is licensed, its product documentation decides it
- Unverified: which Pulumi plans include drift schedules and time-to-live stacks beyond those its pages name, its pricing page decides it
- Unverified: whether Garage runs on one machine and supports bucket lifecycle rules, its features page decides it
- Unverified: best member per category, since members beyond object storage were not compared and a comparison on a target machine decides each
- Unverified: which vendors offer a hosted cache over the Redis protocol, each vendor product page decides it
- Unverified: whether Valkey gives durable queue delivery fit for question [05], its streams and persistence pages decide it
- Unverified: which BuildKit features differ between Colima and a Linux daemon, one build per system decides it
- Unverified: `MemoryMax=` and `CPUQuota=` as the systemd settings behind `limits` of section 08.3, written from memory, its manual pages decide it
- Unverified: size options of Docker's `json-file` logging behind `logs` of a container, written from memory, Docker's logging reference decides it
- Unverified: how `launchd` treats an exit by signal under `{ SuccessfulExit: false }`, written from memory, one trial decides it
- Unverified: retention per unit of systemd's journal (`LogNamespace=`) and `LoadCredential=`, since the page `systemd.exec` was cut off before both
- Owed trial: whether a `user/<uid>` domain of `launchd` runs agents before a login at the screen, a restart followed by SSH decides it
- Owed trial: a stable source of status on `launchd`, `launchctl list <label>` against `launchctl print` decides it
- Owed trial: whether Docker restarts an unhealthy container, which its pages do not state, one trial decides it
- PM2 and s6 were not read for section 08
- Rows marked Excerpt or Partial in section 17 rest on less than a full read, and a full read of each page confirms or corrects them
- Nitric and tsdevstack appeared in search and were not read
- Unverified: whether Souin caches responses on Traefik v3.8, its plugin page and one trial decide it, as one forum report saw no effect [50]
- Unverified: whether `ngx_http_acme_module` supports DNS-01, which wildcard certificates need, its nginx.org reference decides it
- Unverified: which Gateway API version NGINX Gateway Fabric 2.8 conforms to, its release notes decide it
- Unverified: whether a prerelease of Kubernetes or K3s newer than 1.37 exists, since `research/versions.md` reads neither, and their release lists decide it
- Unverified: which workload setting `attempts` of section 08.2 becomes under a cluster, no page was read for it, and Kubernetes' workload reference decides it

## [17]-[SOURCES]

Pages read on 2026-11-12, each with its repository tag or commit where one exists and how much was read:

| [INDEX] | [SOURCE]                                             | [VERSION]                    | [READ]     |
| :-----: | :--------------------------------------------------- | :--------------------------- | :--------- |
|  [01]   | Radius concepts: types, recipes, environments        | Docs `86b1e7bd49`, `v0.62.0` | Full       |
|  [02]   | Score overview and Compose provisioners              | Docs `c46073eedd`, `0.49.0`  | Full       |
|  [03]   | Crossplane introduction and compositions             | `v2.4`                       | Partial    |
|  [04]   | Humanitec resource definitions                       | Read date                    | Excerpt    |
|  [05]   | Aspire documentation text file                       | `v13.6.5`                    | Partial    |
|  [06]   | Encore infrastructure config, testing, posts         | `v1.58.8`                    | Partial    |
|  [07]   | SST linking and components                           | `v4.17.2`                    | Excerpt    |
|  [08]   | NixOS manual, PostgreSQL chapter                     | Branch `release-26.05`       | Partial    |
|  [09]   | Readme of `comin`                                    | `v0.14.0`                    | Full       |
|  [10]   | README of `nixos-anywhere`                           | `1.13.0`                     | Partial    |
|  [11]   | CloudNativePG image volume extensions                | `v1.30.1`                    | Partial    |
|  [12]   | Pigsty README                                        | `v4.5.0`                     | Partial    |
|  [13]   | Dagger services page and API reference               | `v0.21.11`                   | Full       |
|  [14]   | Coder workspace lifecycle and schedules              | `v2.38.7`                    | Excerpt    |
|  [15]   | Incus instance types, creation, properties           | `v7.6.0`                     | Full       |
|  [16]   | Kamal accessories                                    | `v2.12.0`                    | Partial    |
|  [17]   | Uncloud README                                       | `v0.22.0`                    | Partial    |
|  [18]   | Dokploy architecture and databases                   | `v0.31.1`                    | Excerpt    |
|  [19]   | Testcontainers for Node.js documentation             | `v12.2.1`                    | Partial    |
|  [20]   | Pulumi time-to-live stacks and drift                 | Read date                    | Partial    |
|  [21]   | Twelve-Factor App, backing services                  | 2017                         | Full       |
|  [22]   | CNCF Platforms White Paper                           | Read date                    | Partial    |
|  [23]   | OpenGitOps principles                                | `v1.0.0`                     | Full       |
|  [24]   | PostgreSQL versioning policy                         | Read date                    | Partial    |
|  [25]   | GitHub Docker service containers                     | Read date                    | Partial    |
|  [26]   | PGlite introduction                                  | Read date                    | Full       |
|  [27]   | Why DuckDB                                           | Read date                    | Partial    |
|  [28]   | Wing Cloud closure                                   | 2025-04-09                   | Excerpt    |
|  [29]   | Klotho releases                                      | `v0.7.2`, 2024-08-21         | Full       |
|  [30]   | Docker Hub tags of `postgres`                        | Tags updated 2026-11-11      | Partial    |
|  [31]   | Home page of nginx                                   | Read date                    | Partial    |
|  [32]   | Garage README and tags                               | Tag `v2.5.0`                 | Full       |
|  [33]   | RustFS README                                        | `1.0.5`                      | Partial    |
|  [34]   | SeaweedFS README                                     | `4.53`                       | Excerpt    |
|  [35]   | MinIO README and repository state                    | Archived, 2025-10-16         | Partial    |
|  [36]   | Colima README                                        | `v0.10.3`                    | Partial    |
|  [37]   | Kubernetes overview                                  | Read date, `v1.37.2`         | Partial    |
|  [38]   | K3s documentation home                               | Read date, `v1.37.2+k3s1`    | Full       |
|  [39]   | Twelve-Factor App, concurrency                       | 2017                         | Full       |
|  [40]   | Docker Engine overview and Docker contexts           | Read date                    | Partial    |
|  [41]   | Valkey README                                        | `9.1.3`                      | Partial    |
|  [42]   | Apple, Creating Launch Daemons and Agents            | Archive page, read date      | Partial    |
|  [43]   | Manual page `systemd.service`                        | systemd 262                  | Partial    |
|  [44]   | Docker, Start containers automatically               | Read date                    | Partial    |
|  [45]   | Kubernetes workloads                                 | Read date, `v1.37.2`         | Partial    |
|  [46]   | NGINX native ACME announcement                       | 2025-08                      | Excerpt    |
|  [47]   | Module `ngx_http_auth_request_module`                | Read date                    | Excerpt    |
|  [48]   | NGINX Gateway Fabric documentation                   | `2.8`                        | Excerpt    |
|  [49]   | Traefik Kubernetes Gateway API provider              | `v3.8`                       | Excerpt    |
|  [50]   | Souin Traefik middleware and plugin page             | Read date                    | Excerpt    |
|  [51]   | Traefik Enterprise HTTP cache middleware             | Read date                    | Excerpt    |
|  [52]   | Traefik forum, static files behind Traefik           | Read date                    | Excerpt    |
|  [53]   | Rasm `infra/platform-stack.ts`                       | Commit `18b19d2df`           | Full       |
|  [54]   | Manual page `launchd.plist`                          | Read date                    | Unrecorded |
|  [55]   | Manual page `launchctl`                              | Read date                    | Unrecorded |
|  [56]   | Docker reference of `docker container run`           | Read date                    | Unrecorded |
|  [57]   | Docker object labels                                 | Read date                    | Unrecorded |
|  [58]   | Docker reference of `docker container update`        | Read date                    | Unrecorded |
|  [59]   | Manual pages `systemd.unit`, `loginctl`, `sd_notify` | Read date                    | Unrecorded |

Partial marks a page read from its start through every passage cited, and Excerpt marks search passages alone. Rows [54] to [59] were read on 2026-11-14, and Unrecorded marks a page whose reader stated no extent.

Address of each row:
- [01]: https://github.com/radius-project/docs/tree/86b1e7bd49/docs/content/concepts
- [02]: https://github.com/score-spec/docs/tree/c46073eedd/content/en/docs
- [03]: https://docs.crossplane.io/latest/whats-crossplane/ and https://docs.crossplane.io/latest/composition/compositions/
- [04]: https://developer.humanitec.com/platform-orchestrator/docs/platform-orchestrator/resources/resource-definitions/
- [05]: https://aspire.dev/llms-full.txt
- [06]: https://encore.dev/docs/ts/self-host/configure-infra and https://encore.dev/docs/ts/develop/testing
- [06]: https://encore.dev/blog/what-is-infrastructure-from-code and https://encore.dev/blog/encore-cloud-two
- [07]: https://sst.dev/docs/linking and https://sst.dev/docs/components
- [08]: https://github.com/NixOS/nixpkgs/blob/release-26.05/nixos/modules/services/databases/postgresql.md
- [09]: https://github.com/nlewo/comin/blob/v0.14.0/readme.md
- [10]: https://github.com/nix-community/nixos-anywhere/blob/1.13.0/README.md
- [11]: https://github.com/cloudnative-pg/cloudnative-pg/blob/v1.30.1/docs/src/imagevolume_extensions.md
- [12]: https://github.com/pgsty/pigsty/blob/v4.5.0/README.md
- [13]: https://docs.dagger.io/using/services/ and https://docs.dagger.io/reference/api/container
- [14]: https://coder.com/docs/user-guides/workspace-lifecycle and https://coder.com/docs/admin/templates/managing-templates/schedule
- [15]: https://linuxcontainers.org/incus/docs/main/explanation/instances/
- [15]: https://linuxcontainers.org/incus/docs/main/howto/instances_create/
- [16]: https://kamal-deploy.org/docs/configuration/accessories/
- [17]: https://github.com/psviderski/uncloud/blob/main/README.md
- [18]: https://docs.dokploy.com/docs/core/architecture and https://docs.dokploy.com/docs/core/databases
- [19]: https://github.com/testcontainers/testcontainers-node/tree/v12.2.1/docs
- [20]: https://www.pulumi.com/docs/deployments/deployments/ttl/ and https://www.pulumi.com/docs/deployments/deployments/drift/
- [21]: https://12factor.net/backing-services
- [22]: https://tag-app-delivery.cncf.io/whitepapers/platforms/
- [23]: https://opengitops.dev/
- [24]: https://www.postgresql.org/support/versioning/
- [25]: https://docs.github.com/en/actions/tutorials/use-containerized-services/use-docker-service-containers
- [26]: https://pglite.dev/docs/about
- [27]: https://duckdb.org/why_duckdb
- [28]: https://winglang.io/ and https://www.calcalistech.com/ctechnews/article/bj90wnmrjl
- [29]: https://github.com/klothoplatform/klotho/releases/tag/v0.7.2
- [30]: https://hub.docker.com/_/postgres/tags?name=19
- [31]: https://nginx.org/en/
- [32]: https://github.com/deuxfleurs-org/garage/blob/main/README.md
- [33]: https://github.com/rustfs/rustfs/blob/1.0.5/README.md
- [34]: https://github.com/seaweedfs/seaweedfs/blob/4.53/README.md
- [35]: https://github.com/minio/minio/blob/master/README.md
- [36]: https://github.com/abiosoft/colima/blob/main/README.md
- [37]: https://kubernetes.io/docs/concepts/overview/
- [38]: https://docs.k3s.io/
- [39]: https://12factor.net/concurrency
- [40]: https://docs.docker.com/engine/ and https://docs.docker.com/engine/manage-resources/contexts/
- [41]: https://github.com/valkey-io/valkey/blob/9.1.3/README.md
- [42]: https://developer.apple.com/library/archive/documentation/MacOSX/Conceptual/BPSystemStartup/Chapters/CreatingLaunchdJobs.html
- [43]: https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html
- [44]: https://docs.docker.com/engine/containers/start-containers-automatically/
- [45]: https://kubernetes.io/docs/concepts/workloads/
- [46]: https://blog.nginx.org/?p=74612 and https://letsencrypt.org/2025/09/11/native-acme-for-nginx.html
- [47]: https://nginx.org/en/docs/http/ngx_http_auth_request_module.html
- [48]: https://docs.nginx.com/nginx-gateway-fabric/
- [49]: https://doc.traefik.io/traefik/v3.8/reference/install-configuration/providers/kubernetes/kubernetes-gateway/
- [50]: https://docs.souin.io/docs/middlewares/tr%C3%A6fik/ and https://plugins.traefik.io/plugins/6294728cffc0cd18356a97c2/souin
- [51]: https://doc.traefik.io/traefik-enterprise/middlewares/http-cache/
- [52]: https://community.traefik.io/t/is-it-always-necessary-to-use-another-webserver-to-deliver-static-files-or-is-traefik-v2-also-able-to-do-that/5287
- [53]: https://github.com/bsamiee/Rasm/blob/18b19d2df/infra/platform-stack.ts
- [54]: https://keith.github.io/xcode-man-pages/launchd.plist.5.html
- [55]: https://keith.github.io/xcode-man-pages/launchctl.1.html
- [56]: https://docs.docker.com/reference/cli/docker/container/run/
- [57]: https://docs.docker.com/engine/manage-resources/labels/
- [58]: https://docs.docker.com/reference/cli/docker/container/update/
- [59]: no address recorded, pages named by title alone
