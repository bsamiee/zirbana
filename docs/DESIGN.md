# [DESIGN]

Model of the product `BRIEF.md` defines: its kinds and levels, how a form is chosen for each part, its catalog, scheduling, daemons, how an app becomes an image, workers, lifetimes, and reconciliation. `SHAPE.md` states what a consumer writes, and `ARCHITECTURE.md` states how this repository builds it. Scope is macOS and Linux. Systems that no decision of `BRIEF.md` names appear here as evidence alone. Bracketed numbers cite rows of section 17. `<name>` stands for a value a writer chooses.

## [01]-[VERDICT]

Every part of the described product runs in production somewhere, and no system found joins all parts:
- Requests separated from forms chosen per environment exist in Radius, Score, Crossplane, and Humanitec [01] [02] [03] [04]
- App models written in a general-purpose language exist in Aspire, Encore, and SST [05] [06] [07]
- Machines declared whole in code exist in NixOS, with unattended install and deployment by Git push [08] [09] [10]
- Machines, containers, secrets, and a code host declared in one language with plan and drift exist in Alchemy [60]
- PostgreSQL with extensions, pooling, and backup preset exists in Pigsty and CloudNativePG [11] [12]
- One definition feeding development, test, and deployment exists in Aspire and Encore [05] [06]
- Reconciliation without typed commands exists in comin, Crossplane, and Pulumi Deployments [03] [09] [20]
- Values of one module accepted by a field of another, with no glue module, exist in Dagger [13]
- One app model on plain machines and on K3s exists in Dokku [61]

Limits of each system decide what remains to build:
- Radius, Crossplane, and CloudNativePG run on Kubernetes and declare in YAML, and Score declares in YAML and applies nothing [01] [02] [03] [11]
- Aspire and Encore model app and resources, and neither declares a rented machine or repository settings [05] [06]
- NixOS covers machine and services in Nix, hosted vendors and repository settings sit outside it [08]
- Pigsty covers PostgreSQL on Linux through Ansible inventory files [12]
- Alchemy serves TypeScript alone and drives each vendor API through its own generated client [60]

Unbuilt part: one product that holds account resources, machines, a catalog with a self-hosted and a hosted form per member, apps built into images, sandboxes, and fixtures, on rented or owned Linux machines, with a cluster or without one, in every language a consumer writes. Section 15 states its cost.

## [02]-[TERMS]

Words for each part, each with its field term and source:

| [INDEX] | [PLAIN_WORD]                | [FIELD_TERM]          | [MEANING]                                                                | [SOURCE]   |
| :-----: | :-------------------------- | :-------------------- | :----------------------------------------------------------------------- | :--------- |
|  [01]   | Host, VPS                   | Machine               | Linux system with an address, rented or owned                            | [17]       |
|  [02]   | Container for a tool        | Application container | One prebuilt program per container                                       | [15]       |
|  [03]   | Container as a whole system | System container      | Full Linux distribution sharing a kernel with its machine                | [15]       |
|  [04]   | Database and its kind       | Backing service       | Service an app consumes over a network                                   | [21]       |
|  [05]   | Kind of thing               | Resource type         | Interface a request names, with inputs and connection outputs            | [01]       |
|  [06]   | Self-hosted or hosted       | Implementation        | How one resource type is made in one place                               | [01] [22]  |
|  [07]   | Who supplies it             | Capability provider   | Vendor or own machine behind an implementation                           | [22]       |
|  [08]   | Whole set of ready things   | Catalog               | Resource types with their implementations                                | [11]       |
|  [09]   | App                         | Workload              | Built program with its resource requests                                 | [02]       |
|  [10]   | Where it runs               | Compute environment   | Target that takes workloads (machine group, vendor functions)            | [05]       |
|  [11]   | Setup for a purpose         | Environment           | Named place with its choices of form                                     | [01]       |
|  [12]   | How long a thing stays      | Lifetime              | When a thing stops existing: ephemeral, expiring, or stable              | [05]       |
|  [13]   | Making reality match        | Reconciliation        | Agent observes actual state and applies desired state                    | [23]       |
|  [14]   | Reality moved               | Drift                 | Gap between actual resources and recorded state                          | [20]       |
|  [15]   | Nginx and its kind          | Reverse proxy         | Server that takes public requests and forwards each to an app            | [31]       |
|  [16]   | Site                        | Route                 | Host name and path sent to one app port, with its certificate            | [02]       |
|  [17]   | Background process          | Daemon                | Program a host's own supervisor starts, keeps running, and stops         | [42] [43]  |
|  [18]   | Background work of an app   | Worker process        | Process type that handles tasks apart from HTTP requests                 | [39]       |
|  [19]   | How a thing is kept running | Keep                  | Value that states start, restart, attempts, readiness, and stop          | Section 08 |
|  [20]   | What an app is built on     | Base                  | Ecosystem an app's source names, with its package manager and base image | Section 09 |

This file writes four of those terms in the words of `BRIEF.md`: part for a backing service, category for a resource type and member for each product that fills one, form for an implementation, and app for a workload.

Radius calls a form a recipe, Score a provisioner, Humanitec a resource definition, and Crossplane a composition [01] [02] [03] [04]. Account resource is a description used here for repository, DNS zone, private network, secret-store project, and registry, as no source read gives one term for them. Keep is a word of this product, for one value that each supervisor reads in its own form.

Twelve-factor states the central split: app code makes no distinction between a locally run service and a third-party one, and a deploy swaps one for another by changing a resource handle in config [21]. CNCF states the same for a platform: providers maintain backing implementations, and a platform is a thin consistent layer over them [22]. Score draws the remaining line between workload configuration an app owns and infrastructure configuration a platform owns [02].

## [03]-[KINDS]

Kinds of `BRIEF.md` section 05, each usable alone:

| [INDEX] | [KIND]      | [HOLDS]                                                                        | [CARRIED_OUT_BY]                 | [PRODUCES]                           |
| :-----: | :---------- | :----------------------------------------------------------------------------- | :------------------------------- | :----------------------------------- |
|  [01]   | Account     | Repository, DNS zones, private network, secret store, store of state, registry | Engine, at apply                 | Account facts and credentials        |
|  [02]   | Machine     | Capacity alone: a vendor value, or an address of an owned machine              | Engine, at apply                 | Machine value, address and endpoint  |
|  [03]   | Environment | Machines, `on`, `hosting`, `scheduling`, `servers`, `forms`                    | Engine, at resolve               | Form and placement of every part     |
|  [04]   | Part        | Catalog member with its defaults and forms                                     | Engine, at apply                 | Instances, shares, connection values |
|  [05]   | App         | Source, needs, settings, and processes                                         | Engine, at apply                 | Image, routes, releases              |
|  [06]   | Container   | Image, values, and a lifetime                                                  | Engine, at apply or at once      | Container value                      |
|  [07]   | Daemon      | Command a host's own supervisor runs, with `keep`                              | Engine, through a supervisor     | Daemon value                         |
|  [08]   | Operation   | Connect, logs, exec, sandbox, and plan by name                                 | Engine, at once                  | Sessions, reports, sandboxes         |
|  [09]   | Fixture     | Part value started for one test                                                | Engine, for one scope            | Connection values                    |
|  [10]   | Worker      | Handler and its source                                                         | Worker library, inside a program | Background work done                 |
|  [11]   | Vendor      | Machines, code host, DNS, secrets, private network, and hosted forms           | Engine, at apply                 | Vendor values and form values        |

Rules that keep kinds apart:
- No kind holds logic of another: workers know nothing of infrastructure, and daemons know nothing of containers
- Kinds join through fields alone: a field of one shape accepts a value another kind produces
- Values that cross between kinds follow rules [02] and [05] of `SHAPE.md` section 02
- Each field has a default, and a consumer of one kind never declares another to use it
- The product assumes no build tool, tool manager, or orchestrator of a consumer
- A base knows its own ecosystem's package manager and reads it from the lockfile, as a catalog member knows its product
- Vendor modules hold each integration (a machine vendor, a code host, a DNS host, a secret store, a private network), and a consumer imports those it uses
- Consumers pass values a vendor module produces, never an adapter for a vendor
- Packages per language are two, named by role, as `ARCHITECTURE.md` section 04.3 states, and nothing here depends on that split

Fields that join them, as `SHAPE.md` section 03 draws each:

| [INDEX] | [SHAPE]                                          | [FIELD]                                                          | [ACCEPTS]                                                                                         | [DEFAULT]                                                                                  |
| :-----: | :----------------------------------------------- | :--------------------------------------------------------------- | :------------------------------------------------------------------------------------------------ | :----------------------------------------------------------------------------------------- |
|  [01]   | Backend                                          | `account`, `apps`, `environments`, `local`                       | Vendor values, app values, environment values                                                     | None, and `local` exists unstated                                                          |
|  [02]   | Account                                          | `repository`, `zones`, `network`, `secrets`, `store`, `registry` | One vendor value each                                                                             | No `network`: public addresses. No `store`: files under the user's home, for `local` alone |
|  [03]   | Machine                                          | Second argument                                                  | Vendor value of plan and region, or `ssh` value of an owned machine                               | None                                                                                       |
|  [04]   | Environment                                      | `machines`, `on`, `scheduling`, `servers`                        | Machine values, one of them as default, one word of `scheduling`, and the servers of a cluster    | `on` and `servers` are its one machine, and `'machine'`                                    |
|  [05]   | Environment                                      | `forms`, `members`, `backup`                                     | Form values and member values                                                                     | No form, catalog defaults, and no backup                                                   |
|  [06]   | Environment                                      | `instances`, `containers`, `daemons`                             | Part instances, container values, daemon values                                                   | Instances derived, others none                                                             |
|  [07]   | Environment                                      | `apps`, `place`, `routes`, `settings`                            | App values, and rows that pair a process with a machine, a zone with a target, an app with values | Every app, routes derived, others none                                                     |
|  [08]   | App                                              | Second argument                                                  | Source value: a base with a project folder, `files`, or `image`                                   | None                                                                                       |
|  [09]   | App                                              | `needs`                                                          | Part requests, unnamed or named                                                                   | None                                                                                       |
|  [10]   | App                                              | `settings`                                                       | `setting` and `secret` values                                                                     | None                                                                                       |
|  [11]   | App                                              | `processes`                                                      | Process rows, each with `entry`, `port`, `replicas`, `keep`                                       | One `web` process, one replica                                                             |
|  [12]   | Part instance, container, daemon                 | `on`                                                             | Machine value                                                                                     | `on` of its environment                                                                    |
|  [13]   | Part instance                                    | `major`, `serves`                                                | A major of a part that stores data, and apps or named requests                                    | The catalog's major at creation, and every app                                             |
|  [14]   | Daemon, container, app process, self-hosted part | `keep`                                                           | Keep value                                                                                        | Per kept thing, section 08.2                                                               |
|  [15]   | Container, sandbox                               | `lifetime`                                                       | Lifetime value                                                                                    | Per row of section 11                                                                      |
|  [16]   | Fixture, sandbox                                 | First argument                                                   | Part value, or an image for a sandbox                                                             | None                                                                                       |
|  [17]   | Fixture                                          | `instance`                                                       | `'shared'` or `'own'`                                                                             | `'shared'`                                                                                 |
|  [18]   | Reverse proxy member                             | `responseCache`                                                  | A plain object                                                                                    | None, responses pass uncached                                                              |
|  [19]   | Catalog member a consumer composes               | `container`                                                      | Container value                                                                                   | None, each member states one                                                               |

Rows [18] and [19] are outside the first build, as sections 06.3 and 06.2 state.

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
- Self-hosted to hosted: one word, or one value under `forms`, with data moved as section 15 states
- Machines to cluster: one word, with data moved as section 15 states

Logger setup is a fair comparison for every kind. A program configures its logger once where it starts, and code logs through one interface without knowing a destination. Here a backend states values once where it starts, and code that needs a machine, a container, a daemon, or a worker receives one configured.

## [04]-[LEVELS]

Levels of a backend and what a declaration at each one states:

| [INDEX] | [LEVEL]     | [STATES]                                                             | [DEPENDS_ON]       |
| :-----: | :---------- | :------------------------------------------------------------------- | :----------------- |
|  [01]   | Account     | Repository, DNS zones, private network, secret store, store of state | Vendor credentials |
|  [02]   | Machine     | Name, and a vendor value or an address of an owned machine           | Account            |
|  [03]   | Environment | Name, machines, `on`, `hosting`, `scheduling`, `forms`               | Machines, catalog  |
|  [04]   | Instance    | One running part (PostgreSQL server `main`)                          | Environment        |
|  [05]   | App         | Source, needs, settings, and processes                               | Environment        |

Rules that separate levels:
- Machines hold capacity alone, a machine row names no service
- Environments place instances on machines or at vendors, and an environment with one machine places every self-hosted instance there
- Under `'machine'` an environment's `on` is its default machine: implied with one machine, required with several, and a plan refuses by name without it
- `on` is a field of what an environment declares (an instance, a container, a daemon), and an app process moves by a `place(process, machine)` row
- Under `'cluster'` an environment's `on` is refused, and `on` of a thing and a `place` row are a required node constraint, as section 07.4 states
- A machine is in one environment
- A rented machine is created through its vendor's provider, and an owned one is reached by `ssh`, with its key in the account's secret store by machine name
- Apps request a share of an instance (database on a server, bucket in a store, key prefix in a cache), never a server
- Environments own instances, and an instance outlives every app that takes a share of it
- Instances are derived: a first request for a member in an environment creates one shared instance there
- An explicit instance replaces the derived one for its member in that environment, and only a second instance of one member states `serves`
- An app row states no instance class: a dedicated instance is a second one whose `serves` names that app
- An unnamed request is private to its app under the id `<app>.<key>`, and a named request is shared by passing its value
- Every app of a backend runs in every environment, and `apps` of an environment narrows that
- Catalog members hold every setting a writer never repeats (version policy, ports, roles, tuning, backup, metrics)
- Each level reads outputs of its dependency alone: apps read connection values, instances machine facts, machines account facts

Score separates share from server in its default provisioners: `postgres` provisions a database on a shared instance and `postgres-instance` a dedicated instance [02]. Aspire draws the same levels as a server resource with child database resources [68].

Ten machines for unrelated purposes are ten machine rows and as many environments as purposes, since an environment groups machines with choices of form [01]. Placement is one field (`on`) whose default is its environment's own `on`, and it accepts a machine value, so each language's compiler checks that a named machine exists. Swapping a machine edits that one value, and a hundred machine rows are a hundred values that field accepts.

```mermaid
flowchart LR
    rows["App rows"] -->|part and options| request["Request"]
    request --> choice{"Form"}
    environment["Environment rows"] -->|hosting, scheduling, forms| choice
    catalog["Catalog member"] -->|forms| choice
    choice -->|self-hosted, machine| placed["Instance in a container on a machine"]
    choice -->|self-hosted, cluster| scheduled["Instance as a StatefulSet in a cluster"]
    choice -->|hosted| bought["Instance at a vendor"]
    placed --> share["Share"]
    scheduled --> share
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

`SHAPE.md` section 03.2 states values and defaults of `hosting` and `scheduling`, and how `hosting: 'vendor'` finds its vendor. A category that no vendor of a backend offers under `hosting: 'vendor'` is refused at planning by name.

Consequences for a writer:
- App rows never name a form, vendor, machine, port of a part, or credential
- One edited word moves every category of an environment between self-hosted and hosted, and one value under `forms` moves one category
- Options a form lacks fail planning with part, option, and form named, before any change applies
- An option that only some forms support is marked on its field in the engine, and each generated builder's doc comment carries that mark
- A hosted form takes the options of its vendor's service this product integrates, and no raw provider setting passes through
- Categories left out of every app and every environment create nothing

Connection values and settings reach a process as environment variables under one prefix:
- A connection value is `ZIRBANA_<KEY>_<PROPERTY>`, from an app's `needs` key and one property of its category (`ZIRBANA_DB_URL`, `ZIRBANA_FILES_BUCKET`)
- A setting or a secret is `ZIRBANA_<SETTING>`, with an environment's `set` rows applied, and a plan refuses a missing secret by name
- A key or a setting name is written in upper case with an underscore at each word boundary
- Both share one namespace, and two names that yield one variable are refused at check
- The prefix keeps every name clear of `PATH`, `HOME`, and an app's own variables, as SST prefixes its links and Aspire prefixes by resource name [92] [68]
- Each category has one fixed property vocabulary that every member of it emits, modelled on Aspire's connection properties [68]
- A relational database gives `HOST`, `PORT`, `USER`, `PASSWORD`, `DATABASE`, `URL`, and a pooled `POOL_URL`, and a queue or a stream gives `STORE`, `URL`, and `NAME`
- App code reads them through an accessor file the engine generates per app, in that app's language, as `SHAPE.md` section 05.1 draws
- A declared container maps part outputs to the variable names its image reads, through its `env`

Tool configuration is output of the engine. Aspire emits `docker-compose.yaml` from its app model as a publish artifact, and no person writes that file [05]. Generated YAML, INI, or XML that code never reads back satisfies a no-YAML requirement, and hand-written YAML that code parses does not.

## [06]-[CATALOG]

Every category has members this product integrates, each a choice a consumer can set. One of them is the default used when nothing is set, so a bare request is always valid. Anything outside the catalog is a container or a composed part.

### [06.1]-[CATEGORIES]

Capabilities divide by who asks for them. An app requests a share of some, and an environment holds others for every app:

| [INDEX] | [CATEGORY]            | [ASKED_BY]  | [DEFAULT]             | [OTHER_MEMBERS] | [SHARE]            | [RUNS_AS]               |
| :-----: | :-------------------- | :---------- | :-------------------- | :-------------- | :----------------- | :---------------------- |
|  [01]   | Relational database   | App         | PostgreSQL            | None            | Database and roles | Server or vendor        |
|  [02]   | Embedded database     | App         | SQLite                | None            | File on a volume   | Library in app          |
|  [03]   | Embedded analytics    | App         | DuckDB                | None            | File on a volume   | Library in app          |
|  [04]   | Analytical database   | App         | ClickHouse            | None            | Database and user  | Server                  |
|  [05]   | Object storage        | App         | SeaweedFS             | RustFS, Garage  | Bucket and key     | Server or vendor        |
|  [06]   | Cache                 | App         | Valkey                | None            | Key prefix         | Server or vendor        |
|  [07]   | Queue                 | App         | PostgreSQL            | None            | Queue              | Share of a server       |
|  [08]   | Stream                | App         | Valkey                | None            | Stream             | Server                  |
|  [09]   | Reverse proxy and TLS | Environment | Traefik               | nginx           | Route per app      | Server or vendor        |
|  [10]   | Identity              | Environment | None                  | None            | Policy per app     | Outside the first build |
|  [11]   | Telemetry             | Environment | ClickHouse as storage | Victoria        | Endpoint for all   | Outside the first build |
|  [12]   | Backup                | Environment | Object storage        | None            | Path per instance  | Vendor or machine       |
|  [13]   | Secrets               | Account     | Secret store          | None            | Named values       | Vendor                  |
|  [14]   | DNS                   | Account     | Zone                  | None            | Records per route  | Vendor                  |

Placement of products that prompt category questions:
- PostgreSQL is sole member of its category, and a document or key-value store is a separate category that stays empty until an app requests it
- DuckDB belongs beside SQLite, not beside PostgreSQL or ClickHouse: it runs inside its host process and targets analytical queries [27]
- ClickHouse is a server for analytical queries, and one use of it is storage behind telemetry
- Metrics, logs, and traces are one capability an environment holds, and apps reach it through one OTLP endpoint
- Telemetry storage is ClickHouse, the analytical member, and Victoria is its other member: Pigsty builds its monitoring on Victoria with Grafana [12]
- Identity is a category with no member
- Backup is no app request: each form of a stateful member states how it backs up, and `backup` of an environment states where
- Domains, DNS, and machines are infrastructure that parts and apps stand on
- A default changes by one edited line of the catalog, and no app or environment row changes with it

Rows with one member need no selection, and rows with a default need none either. A consumer selects only by naming another member or another form in an environment.

### [06.2]-[MEMBERS_AND_FORMS]

A category, a member, and a form each state their own part of one interface:

| [INDEX] | [LEVEL]  | [STATES]            | [MEANING]                                                                           |
| :-----: | :------- | :------------------ | :---------------------------------------------------------------------------------- |
|  [01]   | Category | Share kind          | What one app receives: a database and roles, a bucket and a key                     |
|  [02]   | Category | Property vocabulary | Outputs every member of it emits, each one an environment variable of an app        |
|  [03]   | Member   | Options             | Fields a consumer can set, each marked by the forms that support it                 |
|  [04]   | Member   | Image pin           | One pin file per member, by digest, that an updater bumps                           |
|  [05]   | Member   | Forms               | One per value that selects it: `machine`, `cluster`, or a vendor's name             |
|  [06]   | Form     | Resources           | Containers, volumes, files, cluster objects, or vendor resources one instance needs |
|  [07]   | Form     | Readiness           | The check that says an instance serves                                              |
|  [08]   | Form     | Share procedure     | Observe, create, retire: a share is reconciled inside a running server              |
|  [09]   | Form     | Backup and restore  | How its data is copied out and brought back                                         |
|  [10]   | Form     | Upgrade             | How a new release is taken, and how stored data is converted                        |

- Backup, restore, and upgrade belong to a form, never to a member: a vendor database has no exec, and an operator runs its own upgrade [73]
- A share is no data: creating a database, roles, and grants, or a bucket and a key, happens inside a running server, drifts, and carries no label
- Aspire creates databases by SQL when a server is ready, and Pigsty in SQL templates [68] [74]
- An embedded member (SQLite, DuckDB) has no instance: it states a volume, a path output, and a backup command, and nothing else
- A member's `machine` form is its image in a container with a volume, and its first `cluster` form is that same image as a StatefulSet with a volume claim [80]
- An operator form (CloudNativePG for PostgreSQL) is a later form of a member, selected as any form is [11]
- Hosted forms ignore scheduling, and each carries the options of its vendor's service this product integrates
- Self-hosted forms carry "the full list of functionality we integrate", in the owner's words, and a hosted form "just the API/SDK of provider integrated"

Members enter a category by one rule, which keeps each default replaceable:
- Each category holds one default and any count of other members, each written once against its category's interface
- Entry needs an open license, a release inside one year, its category's common interface, and a stated backup path
- Each member states which scheduling choices of section 07 it has a form for, and whether it runs on one machine, many, or both
- Members with an archived repository leave their category
- A consumer adds a member the catalog lacks by composing one from containers, without the upgrade and backup logic the product's own members hold
- Composed parts are outside the first build, and one states its outputs as named output kinds, as data

### [06.3]-[REVERSE_PROXY]

Nginx and Traefik are the members of row [09] of section 06.1, and neither defines a machine or a site:
- Nginx is an HTTP web server, reverse proxy, content cache, load balancer, and TCP/UDP proxy [31]
- Its category is reverse proxy: an instance receives public traffic, ends TLS, and forwards each request to an app
- Traefik is the default and is built first, and nginx follows at step [07] of `ARCHITECTURE.md` section 08
- Under `'machine'` each machine runs one instance on ports 80 and 443 for apps placed there, and each route name is a DNS record that points at that machine
- Under `'cluster'` one Gateway API implementation serves an environment, Traefik through its provider [49] and nginx through NGINX Gateway Fabric [48]
- Caddy holds this row in Uncloud [17], and a vendor proxy in front of a machine is its hosted form
- Sites are shares of that instance, as databases are shares of a server: Score names one `route` on a shared Nginx instance [02]
- App rows state no proxy configuration: an app with one process that has a port, under an account with one zone, yields its route, certificate, and DNS record
- Every other route is a `route(zone, target, { host, path })` row of an environment, and it takes a zone value
- Routes are plain values (hostname, port, health path, access policy), and each member writes them in its own form
- The engine configures a proxy through files it writes, never through container labels
- Labels are fixed for a container's life, so changing a route in labels recreates its app, and a process placed on another machine is invisible to a label provider
- Machines are capacity under that instance, and replacing one member with another changes one catalog member and no app row
- Static sites are apps: an app built from a folder of files yields a file-server container every member routes to as an app
- Load balancing is a setting of a reverse proxy member, never a separate row an app requests

Members differ in mechanism alone, and each row below is written once in its member:

| [INDEX] | [CONCERN]    | [NGINX]                                                         | [TRAEFIK]                                                    | [SOURCE]       |
| :-----: | :----------- | :-------------------------------------------------------------- | :----------------------------------------------------------- | :------------- |
|  [01]   | Route source | Generated `server` block, reload                                | File provider, files the engine writes, read without restart | [31] [75]      |
|  [02]   | Certificates | `nginx-acme` module, HTTP-01 and TLS-ALPN-01, no wildcard names | ACME resolver, TLS challenge                                 | [76] [53]      |
|  [03]   | Forward auth | `auth_request` subrequest                                       | `forwardauth` middleware                                     | [47] [53]      |
|  [04]   | Static files | File-server container                                           | File-server container, none built in                         | [52]           |
|  [05]   | Cluster form | NGINX Gateway Fabric, Gateway API v1.6                          | Kubernetes Gateway provider, certificates by cert-manager    | [48] [49] [75] |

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

`responseCache` holds HTTP response caching as a plain object (`{ ttl }`) on a reverse proxy member. Response caching is outside the first build: Traefik's side rests on Souin, a plugin that runs in Traefik's interpreter behind an `experimental` block [50], and Traefik's own HTTP cache middleware is part of Traefik Enterprise [51]. Apps read and write key-value data through their own cache share, and no app code reads an HTTP cache.

### [06.4]-[OBJECT_STORAGE_AND_CACHE]

Object storage shows why the entry rule exists. MinIO's repository is archived, and its README states it is no longer maintained [35]:

| [INDEX] | [MEMBER]  | [STANDING] | [LICENSE]  | [NEWEST_RELEASE]                                | [STATED_SCOPE]                                                                             | [SOURCE]  |
| :-----: | :-------- | :--------- | :--------- | :---------------------------------------------- | :----------------------------------------------------------------------------------------- | :-------- |
|  [01]   | SeaweedFS | Default    | Apache-2.0 | `4.55`, 2026-11-23                              | One binary serving S3, POSIX files, and S3 Tables                                          | [34]      |
|  [02]   | RustFS    | Member     | Apache-2.0 | `1.0.5`, 2026-11-10, with `1.0.0` on 2026-09-16 | Single node and distributed modes, lifecycle, replication                                  | [33]      |
|  [03]   | Garage    | Member     | AGPL-3.0   | Tag `v2.5.0`                                    | Clusters of nodes at separate sites, with no versioning, policies, object lock, or tagging | [32] [77] |
|  [04]   | MinIO     | No member  | AGPL-3.0   | 2025-10-16, archived                            | Unmaintained                                                                               | [35]      |

Redis belongs to row [06] of section 06.1, and it is set at each level with one meaning per level:
- Redis is a product, and its category is cache: a data structure server serving key-value workloads over a network [41]
- Valkey is that row's default member, forked from Redis before Redis changed license [41]
- Catalog level states its category once: interface (Redis protocol), members, memory limit, eviction, and persistence
- Environment level states which form serves it and where, by `hosting` or by one value under `forms`
- App level states one row (`cache: cache()`) and receives an address, a credential, and a key prefix
- That row is identical for self-hosted and hosted forms, and no field of it exists for one side alone
- Hosted counterpart is any vendor service that speaks its protocol, reached by `hosting` or by one value under `forms`
- Durable key-value data (sessions, locks, job state) is a separate request with backup, since eviction and durability conflict in one instance

### [06.5]-[QUEUE_AND_STREAM]

Queue and stream are two categories, each with one default:
- A queue's default is PostgreSQL, through the queue extension that section 06.6 names
- A queue has no instance of its own: its self-hosted form is a share on the environment's PostgreSQL instance, reached at the direct endpoint, never the pooled one
- A stream's default is Valkey streams, as an instance form of its own with no eviction and an append-only file
- A stream never shares a cache instance: a cache evicts, and BullMQ requires `maxmemory-policy noeviction` and persistence of the Redis that holds its work [90]
- Valkey is a member of cache and stream, with one image pin
- What an app's accessor returns for either is `{ store, url, name }`, where `store` is the member's word
- The engine installs a queue's SQL in a backend, and the worker library's own `install` call does so in a program with no backend
- Encore has no PostgreSQL queue, and River, Oban, Graphile Worker, pg-boss, and BullMQ all serve one [69] [89]

### [06.6]-[POSTGRESQL]

Everything the PostgreSQL member fixes, as the example of a part set once. This subsection is the one place that names the member's tools, and `research/postgres-19.md` holds the facts behind it:

| [INDEX] | [CONCERN]                                          | [PRESET]                                                                                                     | [DONE_BY]               | [SOURCE]  |
| :-----: | :------------------------------------------------- | :----------------------------------------------------------------------------------------------------------- | :---------------------- | :-------- |
|  [01]   | Version                                            | Major 19, released 2026-11-19, held per instance until a writer states `major`                               | Catalog                 | [97]      |
|  [02]   | Image                                              | The official `postgres` image at tag `19`, with PGDG packages added                                          | This repository's build | [30] [98] |
|  [03]   | Extensions                                         | Levels: installed in the image of an instance, preloaded per instance, created per database                  | PGDG packages           | [74] [98] |
|  [04]   | Transport                                          | TCP with SCRAM on a Docker network, the private network address across machines, vendor TLS when hosted      | The server              | [68] [96] |
|  [05]   | Pooling                                            | Transaction mode, with a direct endpoint beside it for session features                                      | PgBouncer               | [100]     |
|  [06]   | Roles                                              | Migrator owns schema, runtime holds data privileges alone                                                    | The server              | [74]      |
|  [07]   | Tuning                                             | Memory settings computed when the container starts, from its host                                            | The image's entrypoint  | [74]      |
|  [08]   | Backup                                             | Continuous WAL archive, base backups on a timer, a verify after each, point-in-time recovery                 | pgBackRest              | [99]      |
|  [09]   | Installed as an extension, a share on the instance | SQL-only install, a share on the instance                                                                    | pgmq                    | [88]      |
|  [10]   | Structure                                          | A folder of SQL, compared and applied by a one-off container from the instance's image                       | pgschema                | [71]      |
|  [11]   | Upgrade                                            | `pg_upgrade --swap --jobs`, which keeps optimizer statistics, with the old major's image kept in the catalog | The server              | [96]      |
|  [12]   | Telemetry                                          | Statement statistics and slow-plan logging on: `pg_stat_statements`, `auto_explain`                          | The server              | [96]      |
|  [13]   | Identifiers, checksums, I/O                        | UUIDv7, data checksums on, asynchronous I/O                                                                  | The server              | [96]      |

What the server does itself takes no outside tool. PostgreSQL 19 has no connection pooler, no job scheduler, no queue, and no DDL export functions, so those jobs keep the four tools of rows [05], [08], [09], and [10] [96].

Image:
- The pin is the `19` tag, which exists since general availability on 2026-11-19 [30] [97]
- In PGDG the server package and extension packages sit in component `main` [98]
- pgBackRest and PgBouncer are PGDG packages, pgschema is a release binary, and pgmq is an extension whose control and SQL files are copied from its tag [99] [100] [71] [88]

Extensions:
- An app's request lists extensions by name, and those names act at levels that Pigsty keeps apart as install, preload, and create [74]
- A shared instance installs the union of its apps' lists, and each database creates its own
- Extensions are PGDG packages installed in the instance's own image
- Confirmed for 19 in PGDG: pgvector 0.8.7, PostGIS 3.7.0, pg_cron 1.6.8, pg_partman 5.5.0 [98]
- Not installable on 19, and refused at planning by name: TimescaleDB, ParadeDB `pg_search`
- An extension preloaded per instance takes effect at a restart of that instance

Preset configuration follows 19 [96]:
- `io_min_workers` and `io_max_workers` are set, since `io_workers` is removed
- TOAST compression is lz4, and JIT is off, both the defaults of 19
- `max_locks_per_transaction` is 128
- Authentication is SCRAM alone: MD5 warns, and RADIUS is removed

Connections:
- Containers on one machine reach an instance over TCP with SCRAM on a Docker network, as Aspire does [68], and a Unix socket is no default
- `URL` is the direct endpoint and `POOL_URL` the pooled one
- Transaction pooling breaks session features (`LISTEN`, session locks), so the queue and structure changes use the direct endpoint
- Memory settings are computed at container start from host facts, as Pigsty's templates do [74], so resolving reads no machine

Queue:
- pgmq gives `read` with a visibility timeout, `set_vt` to renew, `read_ct` as attempts, `archive`, and `headers` [88]
- Sending is one SQL function, public by this product's documentation, so a process sends without the worker library and inside its own transaction
- That function is `pgmq.send`, and this product's keyed send where a `key` is stated, since a repeated key in `pgmq.send` would end its caller's transaction with an error
- pgmq is installed as an extension, since its SQL-file install has no upgrade path, and `ALTER EXTENSION pgmq UPDATE` keeps a queue's rows
- Four pieces beside it are this product's own: a unique index on a message's key, a table of schedule slots, three statements fenced by the read count, and grants for an app's role
- A keyed send returns the message that already holds its key, through `INSERT … ON CONFLICT … DO SELECT`
- A schedule slot is one row of the slot table, since a key is free again once its message finishes
- Renewing, completing, and removing match a message's id and its read count, so a handler whose lease lapsed changes nothing another reader holds
- Finished and dead work is archived and kept by age through `pgmq.convert_archive_partitioned`, which needs pg_partman 5.5.1 or later
- A queue's own table stays unpartitioned: a partitioned queue refuses the key index, and its retention deletes work that still waits
- pgmq v1.13.2 states PostgreSQL 15 to 18, and its SQL installs and runs on 19.0 [88]

Structure:
- An app's request names a folder of SQL (`postgres({ structure: './sql' })`), and a value built in code is a second schema language
- pgschema 1.15.0 is Apache-2.0, publishes release binaries, supports PostgreSQL 14 to 18, and refuses a 19 server at its version check [71]
- `pg-schema-diff` is no candidate: it stops at PostgreSQL 17 and publishes no binary [70]
- The tool is built into the instance's image and run as a one-off container from it, on the instance's network
- A change that loses data is applied only when the structure value allows its hazard kind, in the diff tool's own words, as a committed value, so delivery stays one merge
- Changes that add are applied before a release starts, and changes that remove are applied after the old release stops

Backup:
- WAL archiving is continuous, and it is standing configuration of the instance: an `archive_command` and the tool inside its image
- Base backups run from a timer the supervisor driver writes per stateful instance, and the backup tool's own verify runs after each
- pgBackRest 2.60.1 supports 19 through beta 4, and its support of 19.0 is unreleased on its main branch [99]
- `backup` of an environment states the target, and with none a plan warns

Upgrade:
- The server's own `pg_upgrade --swap --jobs` runs in a one-off container, and no outside upgrade image is used
- `pg_upgrade` to 19 refuses a cluster with btree_gist indexes on `inet` or `cidr`, and the upgrade procedure refuses such an instance by name before it stops anything [96]
- Full-text, `pg_trgm`, and `fuzzystrmatch` indexes need a reindex after an upgrade to 19, and the procedure runs it [96]

Evidence that such a member is an existing product class:
- Pigsty packages PostgreSQL with extensions, pooling, point-in-time recovery, and monitoring preset [12]
- CloudNativePG mounts each extension as its own image, a catalog holds image references, and a cluster enables an extension by name [11]
- NixOS takes `services.postgresql.extensions` as a list of names and builds a matching server package with no Dockerfile [08]

### [06.7]-[VERSIONS_AND_UPGRADES]

Version policy is newest by default, and consumer code names no version beyond a held major:
- Newest is the release that the catalog of an installed release of this product names, so a part rises when a project raises this product, and resolving makes no network call
- Each member pins its image by digest in one pin file, which an updater bumps
- Minor releases are taken with a release of this product
- The catalog names a prerelease of a part that stores data where one is the newest
- A major release of a part that stores data is an operation this product runs: a PostgreSQL major upgrade needs a dump and reload or `pg_upgrade`, since data directory format changes between majors [24]
- Each form of a stateful member for that reason states how its stored data is converted, and the engine runs that conversion
- An instance keeps the major it was created with, and a writer states another as `instance(postgres, 'main', { major: 19 })`, the one place consumer code names a version
- When the catalog's major moves past an instance's, a plan stops by name until a writer states `major`
- A major upgrade with no `backup` target is refused: CloudNativePG calls an in-place upgrade "an exceptional operation that carries inherent risks" and strongly recommends a full backup first [73]
- A conversion needs the old major's binaries and extension files, so the catalog keeps an image of each major it can upgrade from
- That is the one exception to the rule that no code serves an older version
- Each kept image is the member's own, since pgautoupgrade publishes bare old-major builds with no extension libraries [72]
- NixOS sets its major explicitly and never floats it [08], which is what held means here

## [07]-[DOCKER_AND_SCHEDULING]

Tools that run containers sit at separate levels, and each level has its own chooser:

| [INDEX] | [TOOL]        | [IS]                                                   | [LEVEL]                | [CHOSEN_BY]       | [SOURCE] |
| :-----: | :------------ | :----------------------------------------------------- | :--------------------- | :---------------- | :------- |
|  [01]   | Docker Engine | Daemon `dockerd`, its API, and client `docker`         | Machine baseline       | Fixed             | [40]     |
|  [02]   | Colima        | Virtual machine on a Mac running Docker by default     | Developer computer     | Operating system  | [36]     |
|  [03]   | Kubernetes    | Platform managing containerized workloads across nodes | Environment scheduling | Environment field | [37]     |
|  [04]   | K3s           | Kubernetes distribution in one binary                  | Environment scheduling | Environment field | [38]     |

### [07.1]-[DOCKER]

Docker is the one container engine. Its client reaches a daemon through an endpoint, and a context holds everything one client needs to manage one daemon [40]. An operating system decides only where that daemon runs and which endpoint reaches it:

| [INDEX] | [COMPUTER]       | [DAEMON_RUNS]                        | [ENDPOINT]                                      |
| :-----: | :--------------- | :----------------------------------- | :---------------------------------------------- |
|  [01]   | Linux            | On that computer                     | `unix:///var/run/docker.sock` [40]              |
|  [02]   | Mac              | Inside Colima's virtual machine [36] | Socket of that virtual machine                  |
|  [03]   | Deployed machine | On that machine                      | Its socket, through a stream forwarded over SSH |

Developer computers are Macs and Linux computers, and every machine is Linux. Row [02] of both tables is for that reason never a setting of a backend:
- On a Mac this product installs, configures, and runs that guest system through Colima on first use
- Colima needs host programs `lima` and the `docker` client beside itself, and the product fetches them with Colima [83]
- Colima's own defaults are 2 CPUs and 2 GiB memory, which do not link a Rust or a .NET build [36]
- The engine's guest takes every processor of the Mac, half its memory, Colima's 100 GiB disk, and no mount, unless `docker` of `local` states a size
- Colima runs as profile `zirbana`, with `COLIMA_HOME` and `DOCKER_CONFIG` under the engine's folder and with `--activate=false` [83]
- A user's own Colima, Docker contexts, and active context stay as they are
- The engine's Docker is derived from the computer alone: its own Colima guest on a Mac, and the system's rootful daemon at `/var/run/docker.sock` on Linux
- It reads no `DOCKER_HOST` and no context, so starting another Docker on that computer moves nothing
- Docker Desktop, a rootless daemon, or another guest on that computer is left as it is and never used
- The engine names its API version on every request, and reports an older daemon's refusal with the command that installs the pinned release
- On a Linux developer computer with no Docker the engine installs it by Docker's own script and adds its user to group `docker`, asking for sudo once
- That script is fetched at a pinned commit with its hash checked, and run at a pinned Engine release
- Until that user's next login the engine runs itself again under `sg docker`, which asks for no password of a member
- A machine's baseline takes the same step, and the engine opens a new SSH connection after it, since a session keeps the groups it began with
- Docker is rootful on a developer computer and on a machine
- A distribution Docker's script does not support is refused with the command to run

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

Docker objects are their own record, by the model Docker Compose proves [66]:
- Each object carries `zirbana.project` and `zirbana.name`, and a container adds `zirbana.config-hash` and `zirbana.image`
- A container is recreated when its config hash or its image digest differs from the wanted one
- A container's restart policy and resources are changed in place
- The hash is SHA-256 in lowercase hex over the RFC 8785 bytes of the engine's create request, with labels, restart policy, and resources left out
- The hash's byte form is frozen and tested, since any change to it recreates every container of every consumer
- A labelled object that no row wants is an orphan, found by its labels and removed at apply
- No state file holds a Docker object

### [07.2]-[MACHINES]

What a machine holds under `'machine'` is a fixed baseline, and nothing else is managed on its host:
- Docker Engine, Git, the join to the account's private network where one is stated, the product's `tend` timer of section 08.5, and daemon units this product writes
- Git is there because Docker's builder fetches a build's input with it, as section 09.1 states, and Docker's own package recommends it [109]
- Docker is installed by Docker's own convenience script at a pinned version, as Kamal, Coolify, Dokploy, and Uncloud install it [62] [64] [65]
- One converge path over SSH brings a rented and an owned machine to that baseline, so it rises with each release of this product
- Cloud-init of a rented machine installs the access key alone
- No general package or file management exists: a thing beyond the baseline is a container or a declared daemon
- A machine is in one environment: one reverse proxy instance holds its ports 80 and 443, and a daemon's name carries one environment

How the engine reaches a machine:
- One SSH connection per machine carries everything: the baseline, supervisor files, Docker's API through a forwarded stream to its socket, the registry tunnel of section 09.2, the Git endpoint of section 09.1, and a build
- `ssh({ host, user })` of an owned machine requires a user with passwordless sudo, since the baseline writes system units
- An account states its private network as a value (`network: tailscale.tailnet()`), and it is optional
- With no private network, machines are reached at their public address
- Containers on two machines of one environment reach each other over the private network address, which the baseline binds
- With no private network, a part or a process placed across machines is refused at planning
- The `tend` timer runs the engine's own Linux binary, which the deploying computer copies to the machine, as `ARCHITECTURE.md` section 04.3 states

### [07.3]-[SCHEDULING]

Cluster or not is one field of an environment, `scheduling`:
- `'machine'`: each machine runs Docker Engine, an environment places each instance on one machine, and no scheduler moves it
- `'cluster'`: the machines of an environment are the nodes of one K3s cluster, and a scheduler places, restarts, and replaces containers [37] [38]

Rules that keep scheduling choices from mixing:
- Scheduling is stated once per environment, never per machine, instance, or app
- Self-hosted forms exist per scheduling choice: a member's `machine` form is a container with a volume, and its `cluster` form a StatefulSet with a volume claim
- Hosted forms ignore scheduling
- Choice of form reads category, then `hosting`, then `scheduling`
- Machines take their baseline from scheduling: Docker Engine under `'machine'`, K3s under `'cluster'`
- App rows are identical under both values
- `replicas` is a field of a process row, with a default of one
- Under `'machine'` replicas run on the machines a `place` row names, with no scheduler, as Kamal runs one role on many hosts and Uncloud places by a list of machines [62] [64]
- Under `'machine'` replicas of a routed process on two machines are refused, since one proxy instance per machine routes to processes on its own machine
- Under `'cluster'` the scheduler spreads replicas
- One environment holds one scheduling choice, and separate environments can differ
- `local` is `'machine'` on a developer computer, with its daemon and endpoint derived from that computer's operating system
- `machine` names a kind and a value of `scheduling`, an accepted double use that `SHAPE.md` section 02 states

Precedent for one field with identical app rows: Score generates Compose files or Kubernetes manifests from one workload file and its workload has no placement field [02], Aspire calls its target a compute environment and requires explicit binding when one model holds more than one [05], a Radius environment names its namespace or cluster [01], and Dokku keeps one app model over its default scheduler and its K3s scheduler [61].

### [07.4]-[CLUSTER]

A cluster is K3s that this product installs on an environment's declared machines:
- `servers` of an environment names the machines that run the K3s server, and every other machine joins as an agent
- One machine implies `servers`, and an even count of servers is refused
- `'cluster'` over one machine is valid: K3s runs every control plane component in one process [38]
- A K3s server needs 2 cores and 2 GB of memory, and an agent 512 MB [78]
- Two environments never share a cluster, since a machine is in one environment
- Nodes run the containerd that K3s packages, and no Docker row applies to them [38]
- A node has no Docker daemon to build on or load into, so under a cluster a registry is an account resource [78]

Parts a cluster needs beside K3s, each installed as part of the cluster baseline:
- A registry, since Dokku on K3s "requires usage of a docker registry" [61]
- cert-manager, since Traefik issues no certificate for a Gateway API listener by itself and its documentation names cert-manager for that [75]
- A storage class for volume claims
- One Gateway API implementation per environment, in place of the Traefik that K3s includes with its Gateway provider off [78]

Placement under a cluster:
- An environment's `on` is refused there: a default machine for everything puts every workload of a cluster on one node
- `on` of an instance or a container, and a `place` row, is a required node constraint: a node selector on a label the engine sets on each node
- It is never a preference, since a plan cannot say whether reality matches one
- Every peer with placement uses a hard constraint: Incus `--target`, Uncloud's machine list, CloudNativePG's node selector [15] [64] [73]

What each thing becomes under a cluster:
- An app process or a container with a volume is a StatefulSet, and any other is a Deployment
- A part instance takes its member's `cluster` form
- A daemon stays what it is: a systemd unit on the node its `on` names, written by the supervisor driver over SSH, with every field honored
- `keep` is read as section 08.2 states, and what a workload controller cannot honor is refused by name
- `ephemeral` and `expiring` lifetimes are refused there by name
- Cluster objects are the driver's record, written by server-side apply under one field manager, with labels

The schema carries `'cluster'` from the first build, and a plan refuses it by name until the cluster step of `ARCHITECTURE.md` section 08. No cluster form of a member and no cluster driver exists before that step.

Kubernetes for that reason sits beside no other part of a backend. It is neither a part nor a machine: it is how an environment runs every self-hosted thing, stated once and read by each catalog member. Writers of app rows never see it.

## [08]-[DAEMONS_AND_KEEP]

Two concepts take two words. A daemon is a kind: a program that a host's own supervisor runs directly. Keep is a value: how any continuously running thing is kept. `SHAPE.md` section 03.4 draws both.

### [08.1]-[SUPERVISORS]

Each level has its own supervisor:

| [INDEX] | [LEVEL]        | [SUPERVISOR]         | [KEEPS_RUNNING]                          | [SOURCE] |
| :-----: | :------------- | :------------------- | :--------------------------------------- | :------- |
|  [01]   | Mac            | `launchd`            | Agent per user, daemon per system        | [42]     |
|  [02]   | Linux computer | `systemd`            | Service unit                             | [43]     |
|  [03]   | Machine        | `systemd`            | Service unit, Docker's daemon among them | [43]     |
|  [04]   | Docker Engine  | Docker's daemon      | Container, by restart policy             | [44]     |
|  [05]   | Cluster        | Workload controllers | Pods of a Deployment or a StatefulSet    | [45]     |

What each source states:
- `launchd` starts daemons on demand, continuously, or at timed intervals, and an agent in a `gui/<uid>` domain runs only while its user is logged in [42]
- Service units of `systemd` describe a process systemd controls and supervises, and `Restart=` states whether it restarts after exit [43]
- Docker restarts a container by policy (`no`, `on-failure`, `always`, `unless-stopped`) and advises against process managers for containers [44]
- Docker's `on-failure` policy "doesn't restart the container if the daemon restarts", and `no` never starts one [85]
- Docker does not restart an unhealthy container: Coolify acts on Docker's health status [65]
- Kamal gates a proxied role on kamal-proxy's own check [62]
- Kubernetes controllers keep a stated count of pods running, and a Deployment accepts no restart policy but `Always` [45] [79]

Supervisors nest. On a machine `systemd` keeps Docker's daemon running and that daemon keeps containers running, and on a Mac `launchd` keeps a guest system running that holds both.

Which supervisor runs a program separates a daemon from a container:
- A program that `launchd` or `systemd` runs directly is a daemon, and a program that Docker runs is a container
- A part stays a part under either: its form decides its supervisor
- App and worker processes are containers with `keep`, never daemons inside containers
- Under `scheduling: 'cluster'` a workload controller runs what Docker runs on a machine, and a daemon stays a systemd unit on its node
- A worker on a bare host with no Docker is a daemon whose `command` is the program that calls `run(...)`, and neither side knows the other
- Colima on a Mac is a job the product writes for itself, `zirbana.colima`, with the keys of Lima's own autostart but `ProcessType` [82]
- `KeepAlive` of `zirbana.colima` is `{ SuccessfulExit: false }`
- Daemons are declared in an environment only, `local` or a named one
- `local` is an environment whose one implied machine is this computer, and no machine value stands for it
- `daemon` is an import of the declaring package, and it needs a root, since the backend name marks whose a daemon is
- A declared daemon is stable: no lifetime applies to it, and it ends when its row is removed

### [08.2]-[KEEP]

`keep` is a field of a daemon, a container, and an app process. On a part it applies to a self-hosted container form alone, and on a hosted or embedded form it is refused:

| [INDEX] | [FIELD]    | [VALUES]                                                        | [DEFAULT]                                                                       | [LAUNCHD]                                                                                                            | [SYSTEMD]                                                                                          | [DOCKER]                                                                                   | [CLUSTER]                                           | [WHERE_REFUSED]                                                                                                                            |
| :-----: | :--------- | :-------------------------------------------------------------- | :------------------------------------------------------------------------------ | :------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------- | :-------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `start`    | `'boot'`, `'login'`, `'manual'`                                 | Per kept thing, the table below                                                 | Domain and folder for boot against login, with `RunAtLoad`. `'manual'`: `launchctl disable`, and `enable` at a start | `enable` under `WantedBy=`, with lingering for `'boot'` under user scope                           | `'boot'`: the restart policy starts it with Docker's daemon                                | On apply                                            | `'boot'` under user scope on a Mac. `'login'` on a container or under a cluster. `'boot'` on a container whose `restart` is not `'always'` |
|  [02]   | `restart`  | `'never'`, `'on-failure'`, `'always'`                           | `'always'` for a container, `'on-failure'` for a daemon                         | `KeepAlive` absent, `{ SuccessfulExit: false }`, or `true`                                                           | `Restart=` with `RestartSec=`                                                                      | `no`, `on-failure`, `unless-stopped`                                                       | Always, by its controller                           | `'never'` and `'on-failure'` under a cluster                                                                                               |
|  [03]   | `attempts` | A count, or `'unlimited'`                                       | `'unlimited'`                                                                   | None, a 10 second `ThrottleInterval` alone                                                                           | `StartLimitIntervalSec=0`, or `StartLimitBurst=` with `StartLimitIntervalSec=infinity` for a count | `on-failure:N` alone                                                                       | None                                                | A count on a Mac. A count with `'always'` on a container. A count under a cluster                                                          |
|  [04]   | `ready`    | `{ http }`, `{ tcp }`, `{ exec }`, or `'notify'`, with `within` | Ready once started, and a probe waits 60 seconds unless `within` states another | Probed by the engine                                                                                                 | `Type=notify` for `'notify'`, else probed by the engine                                            | `{ exec }` is a Docker health check, and `{ http }` and `{ tcp }` are probed by the engine | A startup probe for `within`, and a readiness probe | `'notify'` off systemd. `{ http }` with no port on a row that states none, a daemon among them                                             |
|  [05]   | `stop`     | `{ signal, within }`                                            | `TERM`, 10 seconds                                                              | `ExitTimeOut`, `TERM` then `KILL` alone                                                                              | `KillSignal=`, `TimeoutStopSec=`                                                                   | Stop signal and timeout                                                                    | `within` is the termination grace period            | A signal other than `TERM` on a Mac. A signal under a cluster, unless the image states it                                                  |

- A value a supervisor cannot honor is refused at planning, with its thing, field, and supervisor named
- Docker has one setting for start and restart: a container that must start at boot needs `restart: 'always'`, which is a container's default [85]
- launchd's `KeepAlive` implies `RunAtLoad`, so `start: 'manual'` on a Mac is `launchctl disable`, and a start enables the job [54]
- systemd's own start limit is 5 starts in 10 seconds, so `'unlimited'` writes `StartLimitIntervalSec=0`, and a count includes manual starts [84]
- `ready` is a start gate at apply: for `{ http }` and `{ tcp }` the engine runs one short-lived helper container of a pinned `curlimages/curl` image
- The helper runs in the probed container's network namespace and tries each second until the probe passes or `within` ends
- That helper changes nothing of the probed container, reaches an image with no shell and a server bound to loopback, and reads a closed port as closed
- A published port decides no readiness, since Docker's port proxy accepts a connection before it reaches the container
- `{ http }` passes on an answer below 400 with no redirect followed, and `{ tcp }` on a connection the probed container's own socket accepts
- A daemon's `{ http }` and `{ tcp }` are probed at its host's loopback address, over the engine's SSH connection on a machine
- Under a cluster the engine waits on the rollout's progress deadline, and a long-running workload restarts always [79]
- Backoff is no field, and it differs per supervisor: a flat 10 seconds under launchd [54], `RestartSteps=` and `RestartMaxDelaySec=` under systemd, and doubling from 100 milliseconds to one minute under Docker [56]
- Continuous liveness probes are not offered: the engine is no resident watcher, and no supervisor here gives one to a bare process
- Sockets handed over by a supervisor are not offered: launchd and systemd pass them by different protocols a program must implement
- A unit of systemd that reaches its start limit is not restarted, and lingering starts a user's manager at boot [59]
- An ephemeral lifetime with a `restart` other than `'never'` is refused, since Docker's `AutoRemove` and a restart policy exclude each other
- A container's logs use Docker's `local` driver, which rotates by default at 20 MB and 5 files [85]
- The log driver is set on each container, so the engine's guest, a Linux computer's daemon, and a machine take it alike
- Docker's own setting is `docker: { start: 'login' }` of `local`
- With no `start` the engine starts Docker on the first command of each boot that needs it, and leaves it running

Things that run continuously take `keep` with defaults that fit them:

| [INDEX] | [KEPT_THING]                              | [DEFAULT_START]                     | [DEFAULT_RESTART] | [CONSUMER_PASSES]                    |
| :-----: | :---------------------------------------- | :---------------------------------- | :---------------- | :----------------------------------- |
|  [01]   | Declared daemon                           | Login on `local`, boot on a machine | On failure        | Its `command`                        |
|  [02]   | Docker on a Mac                           | By the engine, on first use         | On failure        | Size of guest system, start at login |
|  [03]   | Docker Engine on Linux                    | Boot                                | Always            | Nothing                              |
|  [04]   | Declared container                        | Boot                                | Always            | Its image                            |
|  [05]   | Part instance, self-hosted in a container | Boot                                | Always            | Stop time limit of a slow store      |
|  [06]   | App process                               | Boot                                | Always            | Nothing                              |
|  [07]   | Worker process                            | Boot                                | Always            | Stop time limit for work in progress |
|  [08]   | Sandbox, development part, fixture        | Manual                              | Never             | Lifetime                             |

### [08.3]-[DAEMON_FIELDS]

Fields of a daemon beside `keep`, and what each becomes under its supervisor:

| [INDEX] | [FIELD]          | [VALUES]                         | [DEFAULT]                                                            | [LAUNCHD]                                                                                                   | [SYSTEMD]                                                       | [WHERE_REFUSED]                                                  |
| :-----: | :--------------- | :------------------------------- | :------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------- | :--------------------------------------------------------------- |
|  [01]   | `command`        | Program and its arguments        | Required                                                             | `ProgramArguments`                                                                                          | `ExecStart=`                                                    | Nowhere: its program is resolved to an absolute path at planning |
|  [02]   | `binary`         | Present, or `file(...)`          | Present on the host                                                  | Uploaded to `daemons/<identity>/` of the engine's folder                                                    | Uploaded to `daemons/<identity>/` of the engine's folder        | Nowhere                                                          |
|  [03]   | `scope`          | `'user'`, `'system'`             | `'user'` on `local`, `'system'` on a machine                         | `gui/<uid>` with `~/Library/LaunchAgents`, `user/<uid>` over SSH, or `system` with `/Library/LaunchDaemons` | `~/.config/systemd/user` or `/etc/systemd/system`               | Nowhere                                                          |
|  [04]   | `env`, `secrets` | A map, and references to secrets | A default `PATH` alone                                               | `EnvironmentVariables`, in a property list of mode 0600                                                     | `EnvironmentFile=` of mode 0600                                 | Nowhere                                                          |
|  [05]   | `cwd`            | A path                           | `~/.zirbana` under user scope, `/var/lib/zirbana` under system scope | `WorkingDirectory`                                                                                          | `WorkingDirectory=`                                             | Nowhere                                                          |
|  [06]   | `user`           | A name                           | Invoking user, or root                                               | `UserName`, system scope alone                                                                              | `User=`, system scope alone                                     | Under user scope                                                 |
|  [07]   | `limits`         | `{ memory, cpus, files }`        | None                                                                 | `NumberOfFiles` in soft and hard limits alone                                                               | `MemoryMax=`, `CPUQuota=` at 100% per processor, `LimitNOFILE=` | `memory` and `cpus` on a Mac                                     |
|  [08]   | `after`          | Daemon values                    | None                                                                 | None                                                                                                        | `After=` with `Wants=`                                          | On a Mac, and a cycle anywhere                                   |
|  [09]   | `logs`           | `{ max }`, a size                | 50 MB                                                                | `StandardOutPath` and `StandardErrorPath`, a file `tend` copies and truncates                               | `StandardOutput=append:`, a file `tend` copies and truncates    | Nowhere                                                          |
|  [10]   | `on`             | Machine value                    | `on` of its environment                                              | None                                                                                                        | None                                                            | Nowhere                                                          |

- A container takes `command` and `on` with the same meaning
- `binary` is present or uploaded, and no package of a distribution is installed for a daemon
- `launchd` has no dependency model and reads `UserName` in the system domain alone [54]
- Boot against login on launchd is decided by domain and folder: `system` for system scope, `gui/<uid>` for the console's owner, else `user/<uid>`
- Homebrew reaches the same rule through its SSH and console checks [81]
- Every daemon states a default `PATH`, `/usr/bin:/bin:/usr/sbin:/sbin` on a Mac and `/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin` on Linux
- Lima and Ollama set a `PATH`, Homebrew sets one where a formula states it, and no `ProcessType` is written [81] [82]
- systemd caps its journal as a whole, and per namespace for a system service alone through `LogNamespace=` [84]
- A daemon's output goes to a file that `tend` rotates, on Linux as on a Mac
- Mode 0600 is this product's choice for a file that holds secrets, which launchctl's rule of no group or world write permits [54]
- systemd's `LoadCredential=` is not used, since launchd has no counterpart [84]
- Under `scheduling: 'cluster'` every row holds as written, since a K3s node runs systemd

Rules for a consumer:
- Consumers state values of those fields and never name a supervisor, a unit file, or a property list
- Every field but `command` has a default, and a daemon declared with `command` alone is complete
- Supervisor files are generated output, as decision [06] of section 16 states for every tool file
- Project-specific choices are values (start at login, size, time limits), and every mechanism is written once

### [08.4]-[ENGINE]

What the engine does for every daemon, with no field to configure it:

| [INDEX] | [CONCERN]             | [ENGINE_DOES]                                                                                                                                              |
| :-----: | :-------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Identity              | Names each daemon `zirbana.<backend>.<environment>.<name>`, as launchd label and as unit name                                                              |
|  [02]   | Removal               | Lists files by the prefix of its backend and environment, `zirbana.<backend>.<environment>.`, then boots out or disables and deletes each one no row wants |
|  [03]   | Drift                 | Renders the wanted file and compares its bytes with disk                                                                                                   |
|  [04]   | Loaded against wanted | Reloads every file it writes in the same step, reads a daemon's presence by its status, and carries a hash of a spec as a label of a container             |
|  [05]   | Update                | On launchd `bootout`, a wait until the job leaves, `enable`, then `bootstrap`. On systemd `daemon-reload`, `enable`, then restart                          |
|  [06]   | Status                | Reads `launchctl list <label>` on launchd, and a unit's own properties on systemd                                                                          |
|  [07]   | Own copy              | Installs a versioned copy of itself at `engine/<version>/zirbana` in its own folder, since a unit cannot point into a project's packages                   |
|  [08]   | Files                 | Writes property lists and units itself, as `ARCHITECTURE.md` section 02.2 states                                                                           |

- Any change converges by restart, and update behavior is no field
- Docker changes restart policy and resources of a container in place and recreates it for anything else [58]
- Output of `launchctl print` is no stable interface [55], and `launchctl list <label>` is the status source, as kardianos/service reads it [81]
- Homebrew reads `launchctl print` first [81]

### [08.5]-[TEND]

`tend` is one timer per host, owned by this product, and it is no daemon of the daemon kind:
- The supervisor driver writes it: a systemd timer with `OnCalendar=*:0/15` and `Persistent=true`
- On a Mac it is a launchd job, `zirbana.tend`, with `StartCalendarInterval` at minutes 0, 15, 30, and 45
- systemd catches up a run missed while a computer was off, and launchd one missed while it slept [54] [84]
- The timer runs the engine's own `tend` command
- It sweeps expiry of containers, as section 11 states
- It removes orphaned fixtures and ephemeral things whose session is gone, as section 12 states
- It rotates log files of daemons
- It sits on this computer, as a user agent on a Mac and a user timer with lingering on Linux, and as a system timer in the baseline of each machine
- It is why no resident agent is needed for expiry on a computer that no scheduled run reaches

## [09]-[APPS_AND_IMAGES]

An app's source value names its project folder on a named base, never a build output. The engine builds that folder into an image inside a container, and an app reaches a machine as a registry reference by digest.

### [09.1]-[BUILD]

Source values, as `SHAPE.md` section 03.3 draws each:

| [INDEX] | [SOURCE]                    | [NAMES]                              | [DEFAULT_BUILD]              | [RECIPE_OF_ITS_PACKAGE_MANAGER]                                                             |
| :-----: | :-------------------------- | :----------------------------------- | :--------------------------- | :------------------------------------------------------------------------------------------ |
|  [01]   | `node(folder, { build })`   | A package folder of a pnpm workspace | The package's `build` script | `pnpm fetch` from the lockfile, offline install, build, `pnpm --filter <app> --prod deploy` |
|  [02]   | `python(folder, { build })` | A project folder of a uv workspace   | None                         | `uv sync --frozen --no-install-workspace`, copy, `uv sync --locked --no-editable`           |
|  [03]   | `dotnet(project)`           | A project file                       | `dotnet publish`             | `dotnet publish -a $TARGETARCH` in a build-platform stage                                   |
|  [04]   | `rust(folder, { bin })`     | A crate folder and its binary        | The binary Cargo names       | `cargo build --release --locked` under cache mounts for the registry and `target`           |
|  [05]   | `files(folder)`             | A folder that needs no build         | None                         | Copied onto the file-server image                                                           |
|  [06]   | `files(folder, base)`       | The output folder of a base's build  | That base's own              | That base's build runs, and the named output folder is served                               |
|  [07]   | `image(reference)`          | An image by digest                   | None                         | None: built by a consumer's own means                                                       |

- The engine generates a multi-stage Dockerfile in memory per base and sends it through Docker's build API, which decision [06] of section 16 allows as it does every generated tool file
- Each base follows its package manager's own published recipe, and nothing is built on the deploying computer's own toolchain
- A Node or Python install made on a Mac holds Mac-only native code and is wrong in a Linux image: uv's guide states that a virtual environment "is platform specific" [94]
- A source value's settings are plain configuration a project states: `build`, `cache`, and `env`
- `build` is an argument list run inside the build stage after the install, at the workspace root (`build: ['pnpm', 'run', 'bundle']`)
- `cache` lists folders kept between builds as cache mounts, for whatever a project's own build writes there
- `env` maps each variable a build reads to a setting value of the app, since a bundler bakes such values into its output
- A secret is refused in a build's `env`, by name: what a bundler bakes in is public
- No install setting exists: an install comes from the lockfile
- The product knows bases and nothing else of a consumer's build: it detects no workspace tool, reads no file of one, asks none for its inputs, and passes none's cache or settings through by name
- The engine finds the workspace root by the base's lockfile at or above the folder
- A build's input is the working tree as Git would commit it: tracked files as they sit on disk, and untracked files that no ignore rule matches
- Ignored files are no input, and a person builds what they see
- No `.dockerignore` and no build file is written by a consumer
- Toolchain versions come from each ecosystem's own fields (`packageManager` and `engines`, `requires-python`, `TargetFramework`, `rust-toolchain.toml`), else from the catalog's newest stable
- Base images are pinned by digest in one pin file per base, as members are
- `image(reference)` is the one escape, and no Dockerfile field exists
- Build caches are cache mounts inside Docker, never a host's caches
- Which files reach an image is each base's own packaging rule: `pnpm deploy` takes a package's `files`, else its ignore files, a Python build backend makes the wheel that is installed, `dotnet publish` takes its items, and a Rust image takes the binary [110]
- `files(folder)` serves the folder as it is

Snapshot:
- Before a build the engine writes that input as one Git tree object, the snapshot, without touching a user's index, branch, or stash
- It is written in process with `gix`: status, the filter pipeline that cleans a disk file into a blob, and the tree editor, which is the pattern GitButler uses and the library Cargo uses to list a package's files [101]
- `git2` is not used: it runs no external filter, so it stores a large-file-storage path wrongly [101]
- The `ignore` crate is not used for a Git repository: it drops files that are tracked and match an ignore pattern [101]
- The snapshot's tree id names the input, and it is content-addressed, so equal content gives an equal id on any computer
- In a clean CI checkout that id equals the tree of `HEAD`, shallow or not, so a laptop and CI agree by construction
- In a Jujutsu workspace the snapshot is the tree of its working-copy commit, which keeps that user's own tracking settings [102]
- The snapshot is limited by Git pathspecs to the paths builds need: one status pass over root files and workspace manifests, then one over each app's paths [101]
- A file outside every app's paths is never read, hashed, or stored
- `plan` and `apply` state the revision and each uncommitted and untracked file that enters a build, with its size ("HEAD <rev> and 3 changed files", listed)
- Nothing is refused for being uncommitted or for its size, and nothing is left out in silence
- A path under large-file storage inside an app's paths is refused by name, since BuildKit's Git source checks out its pointer file [109]
- A submodule inside an app's paths whose remote the builder cannot reach, or that holds uncommitted work, is refused by name
- In a folder that is no Git repository the engine walks it under its ignore files and writes that snapshot into a repository of its own, in its own folder, so the same transport serves it, and its image carries no revision

An app's paths:
- An app's paths are every manifest of the workspace, the root files of its ecosystem, and the source of the app and of the workspace packages it depends on
- Every manifest is among them because a workspace is valid only with each member's manifest present: uv's Docker guide states that a lockfile cannot be checked without them [94]
- Root files are the lockfile, the workspace file, toolchain files, and shared configuration
- That closure is read with nothing kept by a consumer: pnpm from `workspace:` links between `package.json` files, Cargo from path dependencies in its manifests and members in `Cargo.lock`, uv from `uv export --package <app> --only-emit-local`, and .NET from evaluated `ProjectReference` items
- pnpm and Cargo closures are read from the snapshot's manifests and lockfile, where they are stated literally, and no program runs [103]
- uv and .NET closures are exact only as their own tool evaluates them, so the engine runs that tool in a container of that base, over the snapshot's manifests [103]
- That reading is kept under the tree ids of those manifests, so it runs again only when a manifest changes
- No tool of an app is needed on the deploying computer or on a CI runner, which hold Docker and Git alone
- That tool is the app's own, which a computer that runs the app through `up` already holds
- One reading per base serves every computer, so a laptop and CI name the same paths
- Where an app states `build`, the engine cannot know what that command reads, so its paths are the workspace, and its snapshot is the working tree as Git would commit it

How a builder gets the snapshot:
- The builder fetches the snapshot with Git, which BuildKit does natively, so what is built is exactly what is named and no file is read again from disk [109]
- The engine writes the ref `refs/zirbana/snapshots/<tree>`, which for a clean tree points at `HEAD`
- It serves the repository from the deploying computer on a loopback port
- A machine's daemon reaches that port through an SSH remote forward, on the connection that carries the registry of section 09.2, and a local daemon reaches it on loopback
- A generated Dockerfile begins with a `src` stage that fetches the snapshot, and every later stage copies from it, so its text is constant
- `SOURCE` is the Git URL with that ref and its commit as checksum, a named ref and never a bare commit, so the builder's kept repository offers what it has [109]
- A first build fetched 36 MB in a test, and the next, after one changed file, under 1 kB, as `research/build-input.md` records
- The build request carries the Dockerfile alone
- The builder's checkout fixes modes from Git and owner root, so equal snapshots give equal `COPY` keys on any client [104] [109]
- `SOURCE_DATE_EPOCH` and `rewrite-timestamp` are set from the committer time of `HEAD`
- A generated Dockerfile copies manifests and root files, installs, then copies the closure's source, then builds, and it never copies everything before the install
- For a default build the closure chooses those `COPY --from=src` lines, which keeps an unrelated change from invalidating an app's layers
- Git is on the deploying computer and in a machine's baseline, as section 07.2 states

Form of a generated Dockerfile, for `node('./apps/portfolio')`, whose exact text is the engine's:

```dockerfile
FROM scratch AS src
ARG SOURCE
ADD ${SOURCE} /
FROM node:26-slim@sha256:<pin> AS build
WORKDIR /repo
COPY --from=src pnpm-lock.yaml pnpm-workspace.yaml package.json ./
RUN --mount=type=cache,target=/store pnpm fetch --store-dir /store
COPY --from=src apps/portfolio/package.json apps/portfolio/
COPY --from=src packages/<package>/package.json packages/<package>/
RUN --mount=type=cache,target=/store pnpm install --offline --frozen-lockfile --store-dir /store
COPY --from=src apps/portfolio apps/portfolio
COPY --from=src packages/<package> packages/<package>
RUN pnpm --filter portfolio run build
RUN pnpm --filter portfolio --prod deploy /out
FROM node:26-slim@sha256:<pin>
WORKDIR /app
COPY --from=build /out .
```

One manifest line exists per member of the workspace, and one source line per workspace package of the closure. Where an app states `build`, one line copies the whole `src` stage after the install, its command stands where the default build does, and each `cache` folder is a cache mount of that step.

Routes refused as the main path, each a peer of `research/builder-review.md`:

| [INDEX] | [ROUTE]                            | [PEERS]                         | [REFUSED_BECAUSE]                                                                                                                               |
| :-----: | :--------------------------------- | :------------------------------ | :---------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Detection by an outside builder    | Railpack                        | Version 0.x, detection and base images belong to an outside project, and one provider serves one context root where a polyglot root has several |
|  [02]   | Buildpacks                         | Cloud Native Buildpacks, Paketo | A second toolchain, and Paketo's Node buildpack lists no pnpm                                                                                   |
|  [03]   | A Dockerfile a consumer owns       | Kamal, SST, Fly.io              | A build file a consumer writes and keeps                                                                                                        |
|  [04]   | A host build with layer assembly   | .NET SDK, ko, Jib, Encore       | Sound only where output is portable                                                                                                             |
|  [05]   | A host install patched per package | SST, Alchemy                    | A hand-kept list of native packages                                                                                                             |

Rows rest on source [95]. Outside the first build: private-registry tokens as build secrets, layer assembly without a daemon as a fast path for .NET, and file sync and registry layers as transports of a snapshot, where file sync compares size and modification time alone and went stale in a test [109].

Inputs refused, each with its evidence in `research/build-input.md`:

| [INDEX] | [INPUT]                               | [PEERS]                | [REFUSED_BECAUSE]                                                                                                                                            |
| :-----: | :------------------------------------ | :--------------------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | The tree of `HEAD` alone              | Kamal                  | Alone among 29 tools read, it builds `HEAD` and drops the edit, and its users report that as a bug and switch to the working folder for a first deploy [105] |
|  [02]   | Tracked files alone                   | Nix                    | Its most-reacted issue is new files that "seem to not exist" [106]                                                                                           |
|  [03]   | Refusing a tree with uncommitted work | werf, GoReleaser, pnpm | Pipelines that write files trip it, and werf's `--dev` exists because forced commits "can be inconvenient" [107]                                             |
|  [04]   | A `-dirty` suffix on a revision       | Skaffold, buildx       | Every such state looks alike [108]                                                                                                                           |
|  [05]   | A hash of an archive                  | None                   | It changes with a file's time, owner, and order: `touch` on one file changes it                                                                              |

### [09.2]-[IMAGES]

Platform:
- An image is built for its machine's architecture, and emulation is never chosen
- Stages whose output is portable (a Node bundle, .NET) run on the building daemon's own platform
- Stages that produce architecture-specific files run on a daemon of the target's architecture: this computer's when it matches, else the target machine's own daemon, over the SSH connection the engine holds, as Kamal's `remote` builder does [62]
- The generated workflow picks a runner of the machine's architecture

Rebuild:
- A rebuild is decided by a hash over the tree ids of an app's paths, its generated Dockerfile, and its base pins, carried as a label on the image
- That one rule holds with no knowledge of any build tool
- For a base's default build an app's paths are its closure, so a change in them rebuilds it, and a change outside them rebuilds nothing of it
- Where an app states `build`, its paths are the workspace, so any change in the snapshot runs its build
- That app's `cache` folders make an unaffected build short, and a release follows only where the layer digests of the built image differ from those of the one running
- The values that an app's `env` names enter that hash, since a changed value changes what is built
- Git hashed every file, so no file is read again
- An image digest decides no rebuild, since identical builds can differ in digest
- `plan` compares that hash with the label on the current image and says which of the two cases holds for each app, and only `apply` builds
- BuildKit's own cache keys of `COPY` are content-based and ignore modification times, so the engine keeps no second rule for cache hits [104]
- `up` runs apps through `exec` with no image

Labels:
- An image carries `org.opencontainers.image.revision`, the commit of `HEAD`
- It carries the snapshot's tree id, and whether uncommitted work entered
- For a build with uncommitted work the ref `refs/zirbana/snapshots/<tree>` points at a snapshot commit the engine writes, parent `HEAD`, so `git show` gives back exactly what was built

Transport:
- Every app image is a registry reference by digest
- Under `'machine'` the registry is tunnelled: a registry on the deploying computer, reached from each machine by an SSH remote forward, which is Kamal's mechanism [62]
- A tunnelled registry needs no account resource
- Under `'cluster'` a registry is an account resource, since a node has no Docker daemon to load into

### [09.3]-[RELEASES]

Replacing a release of an app process follows one sequence, which is kamal-proxy's [63]:
1. Start the new container beside the old, with no published port
2. Gate on its health
3. Switch the proxy's route to it
4. Drain the old one
5. Stop the old one

- A process with no port follows that order without the route: start, gate on health, then stop the old one
- Stop-first applies to a process that holds a host port and to a single holder of a volume, which is Uncloud's rule [64]
- Settings and connection values reach a release as its variables, and a changed value is a new release
- Structure changes that add are applied before a release starts, and changes that remove after the old release stops
- A part instance is no release: Kamal states the same of its accessories, which a deploy leaves alone [16]

## [10]-[WORKERS]

Worker names separate things, and none is a catalog category:
- Worker process is a process type of an app: twelve-factor gives HTTP requests to a web process and background tasks to a worker process [39]
- Vendor function platforms (Cloudflare Workers) are hosted compute environments, and running a worker on one is outside the first spec
- The worker library is for self-hosted backends and for general worker creation in any program
- A worker is background work of any program, written as app code against the worker library, and no app requests one as a part

The worker builder is neutral and knows nothing of infrastructure. `SHAPE.md` section 05 draws it, its fields, its sources, and where a worker runs, and `ARCHITECTURE.md` section 05 states its shared core and the runtimes that core reaches.

What each source needs and promises as a process of an app:

| [INDEX] | [SOURCE]   | [NEEDS]                                          | [PROMISES]                                                                                    | [MECHANISM]                                                                                            |
| :-----: | :--------- | :----------------------------------------------- | :-------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------- |
|  [01]   | `queue`    | Queue share under `needs`, or `memory()`         | At least once, no ordering, a lease renewed while a handler runs, a dead place after attempts | A visibility timeout per message, and a read count as attempts                                         |
|  [02]   | `stream`   | Stream share under `needs`                       | Replay from a position, and order for one reader                                              | The worker's name as consumer group, its position in the store, and a lease key that allows one reader |
|  [03]   | `schedule` | A cron expression and the queue it enqueues into | Each time slot enqueued once                                                                  | A store-side dedup per slot, as Graphile Worker, pg-boss, and BullMQ do [89]                           |

- `memory()` is a constructor, and what it returns is a queue with no store: the same fields and promises with no durability
- A memory queue is the test mode and the form for a program with no backend, as Apalis, Oban, and River each offer one for tests
- No source listens for HTTP: no worker library read has an HTTP listener as a source, and a webhook is a route of the app's own server that calls `send`
- A schedule is correct under replicas with no knowledge of replicas, since the store deduplicates each slot
- A schedule's queue belongs to its worker alone, and cron is read in UTC
- A schedule over a memory queue is single-process, and its promise says so
- One worker reads one queue in one program, and a second is refused by name
- Records of a stream arrive in batches, and a start position is a field
- `concurrency` above one on a `stream` source is refused, and under replicas all but one replica of a stream worker idle on the lease
- Lease renewal stops when a handler's `timeout` passes, and the old handler can still be running
- `timeout` is cooperative: it reaches a handler through its language's own cancellation
- Cancel and shutdown reach a language through poll, as Temporal's core delivers them [91]
- An option a member cannot honor is refused by name
- `research/packaging-and-workers.md` records what each store means for a lease, for ordering, and for a dead place

How a worker meets a backend, with neither side knowing the other's logic:
- A process row of an app states that a process exists, since nothing else tells a machine to start it
- Needs of an app are shared by every process of that app
- Image, restart policy, credentials, telemetry endpoint, and queue address are derived, and no row states them
- Nothing about a worker's schedule or queue reaches a deploy: a worker process is long-running, and its sources run inside it
- A path inside one port is app code, and a path that splits one host name across processes is a declared route
- The library's link to a backend is plain data: what an app's accessor returns, `{ store, url, name }`, or that value stated by hand
- Sending goes through the library's core, and with the default store through one public SQL function, as section 06.6 states
- River, pg-boss, and Graphile Worker let a caller enqueue inside its own transaction [89]
- A payload is JSON on the wire, typed where each language wraps a queue, with no schema across languages, as no peer publishes one

Redis is no requirement of a worker. A `queue` source needs a member of row [07] of section 06.1, and a `stream` source one of row [08].

Encore shows declared sources in production: an app declares Pub/Sub topics and cron jobs in code, runs them in memory locally, and gets vendor queues when deployed [06].

## [11]-[LIFETIMES]

Values of a lifetime state when a thing stops existing:
- Ephemeral: removed when it stops or when its session's last connection closes
- Expiring: removed after a stated time, which a stated condition (activity) can renew
- Stable: removed by a stated act of a person alone

Lifetime belongs to an instance, never to a category. One catalog member serves every row below:

| [INDEX] | [KIND]           | [LIFETIME]                       | [CREATED_BY]       | [ENDS_WHEN]                          | [DATA]                 | [STATE_UNIT]        |
| :-----: | :--------------- | :------------------------------- | :----------------- | :----------------------------------- | :--------------------- | :------------------ |
|  [01]   | Account resource | Stable                           | Reconcile          | Never, removal is refused            | Protected              | Account             |
|  [02]   | Machine          | Stable                           | Reconcile          | Row removed and retired              | On volumes and backups | One per machine     |
|  [03]   | Part instance    | Stable                           | Reconcile          | Row marked retired                   | Outlives versions      | One per environment |
|  [04]   | App release      | Stable                           | Reconcile on merge | Next release replaces it             | In its shares          | One per app         |
|  [05]   | Sandbox          | Expiring, or stable              | One command        | Stated time, or by hand              | Disposable             | None of a backend   |
|  [06]   | Development part | Ephemeral container, kept volume | `up`               | Session end                          | Kept on its volume     | None                |
|  [07]   | Fixture          | Ephemeral                        | Test process       | Scope end, or last connection closed | None                   | None                |

Reasons for each boundary:
- State units follow lifetimes, since a plan for one unit cannot destroy things of another
- Removing a stateful row never deletes data: removal marks an instance retired, and deletion is a separate stated act
- Rows [05] to [07] never enter a state unit of a backend, which keeps a failed test or closed editor from changing one
- Row [06] is Aspire's default: a container that ends with its session, over a volume that stays [05]
- `ephemeral` and `expiring` are refused under a cluster by name

Row [05] is a container made on a whim, designed as follows:
- One command takes a part value or an image, and returns connection values
- It is an application container [15]
- It runs on this computer unless `on` names a machine
- It sits outside every environment, and labels on its container are its record
- Its lifetime is expiring by default and stable where stated
- No sandbox receives production credentials or a share of a production instance

Where expiry is kept, for every container with a lifetime:
- Policy and first deadline are labels, which Docker fixes for the life of a container [57]
- A renewed deadline is one marked file per thing, `deadlines/<container name>` in the engine's folder on the host where `tend` runs
- The deadline file holds the deadline and the bytes received at the last sweep
- A lost file falls back to the label, so a loss fails toward removal
- `tend` of section 08.5 sweeps each host and removes what has expired
- An ephemeral container is created with Docker's `AutoRemove`, so a stop removes it with no sweep
- Lifetimes apply to containers, and a declared daemon has none

What renews an expiring thing, as `renew: 'activity'`:
- An act through the engine: `connect`, `exec`, or `logs`
- A change in the bytes the container received over its networks between two sweeps of `tend`
- A renewal moves a deadline to the later of itself and now plus the stated time, which is Coder's rule [86]
- A renewal is written only when it moves the deadline by 5% of the stated time
- Modal counts a running `exec` and an open tunnel connection as activity, and E2B a stated act alone [87]

Existing forms of each part: Coder creates workspaces from templates and stops or deletes idle ones [14], Incus deletes an ephemeral instance when it stops and has no expiry key for an instance [15], and Pulumi destroys a stack at a stated time [20]. Dormancy deletion in Coder and time-to-live stacks in Pulumi are paid features [14] [20], which leaves expiry to a sweep of this product.

## [12]-[TESTS]

Rules for fixtures:
- Fixtures are ephemeral: the engine starts one for a scope of test code and removes it at that scope's end, and no state unit knows it
- A fixture is the part value an app declares, started from that member's catalog image with its extensions and settings
- An app's accessor file holds its fixtures by `needs` key, each one the declared part value, so a test in any language starts one without running the definition
- Tests never reach a development or deployed instance
- Test dependencies enter a project with their first importing test

Who owns cleanup:
- One detached engine process per user owns the cleanup of every fixture and ephemeral thing
- The process listens on the Unix socket `session/<engine version>.sock` in the engine's folder
- It is keyed by engine version, and exits 60 seconds after it holds no label
- Each caller holds a connection under a session label, the hash of its test runner's process id and start time
- The process counts connections per label
- Ten seconds after the last connection of a label closes, it removes every container, volume, and network of that label
- It sits outside its caller's process tree, so a killed test, an interrupt, or a cancelled CI run that kills a whole process group leaves it running
- Both peers that solve this place the owner outside the tree: Testcontainers' Ryuk in a container that counts connections, and Aspire's orchestrator started detached with its caller's process id [67] [68]
- One Ryuk serves every Testcontainers language, and a Rust library with in-process cleanup alone leaks on an uncatchable kill [67]
- Containers are created with Docker's `AutoRemove`, and `tend` is the backstop for whatever outlives that process

Choice by what a test needs:

| [INDEX] | [TEST_NEEDS]                             | [USES]                                                               | [STATED_AS]                                 |
| :-----: | :--------------------------------------- | :------------------------------------------------------------------- | :------------------------------------------ |
|  [01]   | Logic alone                              | No fixture                                                           | Nothing                                     |
|  [02]   | SQL with no extension or server behavior | In-process engine                                                    | A test's own choice, outside this product   |
|  [03]   | Database on a production-like server     | One server per test run, one fresh database per test from a template | `fixture(part)`, the default for PostgreSQL |
|  [04]   | Control of a server process              | One container per scope                                              | `fixture(part, { instance: 'own' })`        |

Evidence per row:
- Row [02]: PGlite is PostgreSQL compiled to WASM inside a client library, started and discarded per test [26]
- Row [03]: Encore serves test databases from one cluster with a template database per run (`CREATE DATABASE … TEMPLATE`) [69]
- Row [03]: Testcontainers restores a PostgreSQL snapshot between tests by a template database [19]
- Row [03]: Aspire starts its whole app model for a test on random ports and removes it on dispose [05]
- Row [04]: tests that pause a server or cut its network need a container no other test shares

Testcontainers proves rows [03] and [04] as a library: containers are declared in test code, and a reaper container removes leftovers [19]. It is one library per language, and here the engine does that work once for every language, so no second container library enters a project. GitHub service containers fail the requirements: they are workflow YAML, need a Linux runner, and exist in CI alone [25].

## [13]-[RECONCILIATION]

OpenGitOps states four properties: desired state is declarative, versioned and immutable, pulled automatically, and continuously reconciled [23].

Path from a declaration to reality:
1. Pull requests change rows, and CI plans every affected state unit, posts each plan, and fails where a committed accessor file or the workflow file is stale
2. Merge to a main branch plans those units again and applies each in dependency order: account, machines, environments, apps
3. Scheduled runs plan every unit and report drift, and `tend` on each host removes expired things
4. A failed apply stops its unit where it failed and fails its run, and the next plan reads what exists

No person types a deploy command on that path. Pulumi offers scheduled drift detection with remediation as a paid feature [20], and here a scheduled plan of the engine does that work.

Reconciliation is push:
- A person's computer or a CI run reaches each machine and applies, and no agent on a machine polls a repository
- Every deploy peer read pushes: Kamal, Coolify, Dokploy, and Uncloud [62] [64] [65]
- `tend` runs on each host for what must happen between runs
- comin shows pull as a resident agent that polls Git from each NixOS machine [09], and it fits no fixed baseline on a stock distribution
- A change made by hand on a machine stays until the next scheduled run

Drivers of the engine reconcile, and `ARCHITECTURE.md` section 02 states what each reaches and which record it keeps. Limits of what a scheduled plan sees:
- Drift is found in what a driver reads: labelled Docker objects, marked files and units on a machine, shares inside a running server, cluster objects, and vendor resources in state
- A thing made by hand beside those (a package, an unmarked file, an unlabelled container) is unseen
- A stateful instance whose machine or form changes with no move stated is refused by name, and no plan moves data by itself

One entry serves every caller. Local development, CI, and scheduled runs call the engine with an environment name, and nothing is done once in a workflow file, again in a shell script, and again in a build tool. A delivery workflow file in a consuming repository is generated output that no person edits, as decision [06] of section 16 states for every tool file. It is one GitHub Actions file that plans on a pull request and applies on a merge, in YAML because GitHub accepts no other form, and it is no workflow builder. `generate` writes it with the accessor files, and the plan run's stale check guards it.

Operations take a name and nothing else:

| [INDEX] | [OPERATION] | [INPUT]                           | [DERIVED_FROM_STATE]                                            |
| :-----: | :---------- | :-------------------------------- | :-------------------------------------------------------------- |
|  [01]   | Connect     | Machine or instance name          | Address, user, key, host key, client program                    |
|  [02]   | Logs        | Machine, instance, app, or daemon | Log source and time range default                               |
|  [03]   | Exec        | Name and command                  | Same as connect                                                 |
|  [04]   | Sandbox     | Part or image, lifetime, and `on` | Connection values, on this computer unless `on` names a machine |
|  [05]   | Plan        | Nothing or one unit name          | Affected units                                                  |

Starting from nothing has an irreducible manual part:
- One person opens vendor accounts and creates one credential in each
- That person places each credential in one secret store, under the variable names its provider reads (`HCLOUD_TOKEN`), and names it under `account`
- A value a provider requires and no variable holds is read through the credential at planning, as Cloudflare's account through its token
- The engine reads each credential by that name and passes it to OpenTofu
- A backend with `local` alone needs nothing more: its stored state sits in files under that person's home
- Any environment with machines names one bucket under `account`, which that person creates, since no unit can create the store its own record sits in
- A bucket under `backup` is an account resource the account unit creates
- A bucket serves owned machines: a CI run that applies on merge holds no file from a person's home
- The root key of stored state sits in that secret store, or in a key file under home for `local`, and it feeds OpenTofu's state encryption [93]
- That person runs a first apply from their own computer, since no CI identity exists before it
- Bootstrap unit creates secret-store configs, repository settings, and CI identity from those credentials
- Reconciliation by CI takes every later change
- Bootstrap unit reads no value that it declares

Other systems carry such a step: nixos-anywhere needs SSH access to an existing machine [10], and Radius needs a Kubernetes cluster for its control plane [01].

## [14]-[PRIOR_SYSTEMS]

Search covered systems found by description through web search on 2026-11-12, then documentation of each row, and on 2026-11-14 the source of the rows that `research/builder-review.md` records:

| [INDEX] | [SYSTEM]                          | [PROVES]                                                                                     | [STOPS_AT]                                                |
| :-----: | :-------------------------------- | :------------------------------------------------------------------------------------------- | :-------------------------------------------------------- |
|  [01]   | Radius                            | Type as interface, recipe per environment                                                    | Kubernetes control plane, YAML and Bicep                  |
|  [02]   | Score                             | Workload file with typed resource requests                                                   | YAML, generates files, applies nothing                    |
|  [03]   | Crossplane                        | Custom types over continuous reconciliation                                                  | Kubernetes, YAML                                          |
|  [04]   | Humanitec                         | Most specific definition wins per context                                                    | Vendor product                                            |
|  [05]   | Aspire                            | App model in C#, TypeScript, or Python for run, test, and deploy                             | No machine or account level                               |
|  [06]   | Encore                            | Resources declared in app code, test databases                                               | Own framework, cloud through its service                  |
|  [07]   | SST                               | Typed links from resource to runtime code                                                    | AWS and Cloudflare components                             |
|  [08]   | NixOS                             | Machine and services whole in code                                                           | Nix language, no vendor resources                         |
|  [09]   | comin                             | Pull reconciliation of machines from Git                                                     | NixOS and nix-darwin                                      |
|  [10]   | nixos-anywhere                    | Unattended install over SSH                                                                  | Needs a reachable machine                                 |
|  [11]   | CloudNativePG                     | Extensions by name from an image catalog, upgrades run by an operator                        | Kubernetes 1.35 or later for image volumes, PostgreSQL 18 |
|  [12]   | Pigsty                            | PostgreSQL distribution with presets                                                         | Ansible inventory, one capability                         |
|  [13]   | Dagger                            | Containers and services in code, values passed across modules                                | Pipeline lifetime                                         |
|  [14]   | Coder                             | Template once, instance per request, idle stop                                               | Development workspaces                                    |
|  [15]   | Incus                             | System container, application container, VM under one command                                | Imperative commands                                       |
|  [16]   | Kamal                             | Accessories on named machines, releases switched by its proxy, a registry tunnelled over SSH | YAML, a Dockerfile, no Kubernetes                         |
|  [17]   | Uncloud                           | Machines joined without a control plane, placement as a list                                 | Compose files, imperative by choice                       |
|  [18]   | Dokploy                           | Databases and apps on own machines                                                           | State in its database, Swarm on every server              |
|  [19]   | Testcontainers                    | Test-lifetime containers declared in test code, one reaper outside the test                  | Tests alone                                               |
|  [20]   | Pulumi Cloud                      | Scheduled drift runs, stacks with expiry                                                     | Paid tiers                                                |
|  [21]   | Alchemy                           | Machines, Docker, secrets, and a code host in one language, with plan and drift              | TypeScript alone, own client per vendor                   |
|  [22]   | Dokku                             | One app model on plain machines and on K3s                                                   | Apps alone, a registry and cert-manager under K3s         |
|  [23]   | Docker Compose                    | Labels and a frozen config hash as the only record                                           | One daemon, YAML                                          |
|  [24]   | Railpack, Cloud Native Buildpacks | Image from source with no build file                                                         | Detection outside the product, or a second toolchain      |

Nearest whole systems:
- Alchemy covers account resources, machines, and containers in code with plan and drift, in one language [60]
- Aspire with its Radius target joins an app model in code to recipes per environment, as a prototype that needs Kubernetes [05]
- NixOS with comin and nixos-anywhere covers machine, services, install, and reconciliation [08] [09] [10]
- NixOS lacks hosted forms, account resources, and app requests

Aspire states its own boundary: it is no cloud provider or production runtime [05]. Its Docker Compose target writes files and applies them with a container runtime where its CLI runs [05]. Option marking per form exists before any hosted form here, since Aspire released a container resource republished as a hosted one and marks that route obsolete, in favour of a separate hosted resource type [68].

Absence of one system covering every level holds for the rows of this section alone.

## [15]-[COSTS]

Costs of the unbuilt part, each with its evidence:
- Catalogs are maintained products: each member and form is code that follows upstream releases and runs major upgrades of stored data [24]
- Bases are maintained: each follows its package manager's recipe and its base image
- Shared interfaces narrow to what every form offers, and a feature of one vendor has no place in a shared row
- Changed rows move no data: twelve-factor swapping concerns app code [21], and moving a database between forms or machines is a migration
- A changed placement or form of a stateful instance is refused until a move is stated
- Machines under `'machine'` have no scheduler, which leaves placement, restart, and replacement of a release to the engine
- One machine has no failover, and a major upgrade of a stateful part there stops that part while it runs
- Radius, Crossplane, and CloudNativePG stand on Kubernetes [01] [03] [11], and Score needs none and generates files without running them [02]
- Each scheduling choice an environment can state doubles self-hosted forms of every member, and each added member multiplies them again
- A cluster adds a registry, cert-manager, and a storage class to what an account and an environment hold [61]
- Machines to cluster moves every stateful instance, which is a data migration and no row edit
- One schema serves every language, and a changed shape is a change of that contract for every declaring package at once
- The catalog keeps an image of each major of a stateful part that it can upgrade from
- A prerelease of a part that stores data carries tools that state no support for it yet, which the trials of `ARCHITECTURE.md` section 09 run
- Companies selling infrastructure derived from code closed or stalled: Wing Cloud shut down in April 2025 [28]
- Klotho published its newest release on 2024-08-21 [29]
- Aspire and Encore published releases in November and October 2026 [05] [06]

Scope that keeps cost bounded: members a first consumer requests, one self-hosted form each until the last build step adds its cluster form, declaring in one language first, and a hosted form only where that consumer uses one.

## [16]-[DECISIONS]

Decisions of `BRIEF.md` section 10 govern. Decided for the model, each with its reason:

| [INDEX] | [DECISION]                                                                                                                                                                                                                                                                                                                                                                                                                                                 | [REASON]                                                                                                                                                                                                                          |
| :-----: | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Member, form, and instance are separate                                                                                                                                                                                                                                                                                                                                                                                                                    | Rows [01] to [04] of section 14 separate them                                                                                                                                                                                     |
|  [02]   | Apps request shares, environments own instances                                                                                                                                                                                                                                                                                                                                                                                                            | Data outlives apps, shares isolate apps                                                                                                                                                                                           |
|  [03]   | One `hosting` choice per environment, `forms` per category                                                                                                                                                                                                                                                                                                                                                                                                 | One choice stated once, most specific wins                                                                                                                                                                                        |
|  [04]   | Lifetime sits on an instance                                                                                                                                                                                                                                                                                                                                                                                                                               | One member serves deploy, sandbox, session, and test                                                                                                                                                                              |
|  [05]   | Machine rows and every non-secret value sit in code                                                                                                                                                                                                                                                                                                                                                                                                        | Review, history, and types at edit time                                                                                                                                                                                           |
|  [06]   | Tool files are generated and never parsed                                                                                                                                                                                                                                                                                                                                                                                                                  | Code is source, files are output                                                                                                                                                                                                  |
|  [07]   | Merge applies, schedule checks drift, no hand deploy                                                                                                                                                                                                                                                                                                                                                                                                       | Every GitOps property but pull, without an agent                                                                                                                                                                                  |
|  [08]   | Fixtures are ephemeral, started by the engine from catalog images                                                                                                                                                                                                                                                                                                                                                                                          | Tested server equals deployed server                                                                                                                                                                                              |
|  [09]   | App rows stay beside each app                                                                                                                                                                                                                                                                                                                                                                                                                              | Adding an app edits its own file and one line at root                                                                                                                                                                             |
|  [10]   | Kinds join through fields that accept plain values                                                                                                                                                                                                                                                                                                                                                                                                         | No kind holds logic of another                                                                                                                                                                                                    |
|  [11]   | Daemon is a kind a host's supervisor runs, and keep is one value for everything kept                                                                                                                                                                                                                                                                                                                                                                       | Two concepts take two words (council review, 2026-11-14)                                                                                                                                                                          |
|  [12]   | Cache rows are identical for self-hosted and hosted                                                                                                                                                                                                                                                                                                                                                                                                        | App code makes no distinction between them                                                                                                                                                                                        |
|  [13]   | An environment's `on` is its default machine, and an app process moves by a `place` row                                                                                                                                                                                                                                                                                                                                                                    | A choice sits at its highest level, and apps name no machine (council review, 2026-11-14)                                                                                                                                         |
|  [14]   | A route takes a zone value, and is derived only for one process with a port under one zone                                                                                                                                                                                                                                                                                                                                                                 | A derived route must have one reading (council review, 2026-11-14)                                                                                                                                                                |
|  [15]   | An app declares its settings and secrets, and an environment overrides them                                                                                                                                                                                                                                                                                                                                                                                | Values differ per environment, and secret values stay in the secret store (council review, 2026-11-14)                                                                                                                            |
|  [16]   | Connection values are `ZIRBANA_<KEY>_<PROPERTY>` variables and settings `ZIRBANA_<SETTING>`, read through a generated accessor                                                                                                                                                                                                                                                                                                                             | One variable cannot carry a bucket and its key, and no name collides with `PATH` or an app's own (builder review, 2026-11-14)                                                                                                     |
|  [17]   | An unnamed request is private to its app, and a named one is shared by passing it                                                                                                                                                                                                                                                                                                                                                                          | Identity of a shared thing must survive in a document (council review, 2026-11-14)                                                                                                                                                |
|  [18]   | An app row states no instance class, and a second instance with `serves` is the dedicated one                                                                                                                                                                                                                                                                                                                                                              | Environments own instances (council review, 2026-11-14)                                                                                                                                                                           |
|  [19]   | Nothing of a worker's sources reaches a deploy                                                                                                                                                                                                                                                                                                                                                                                                             | A worker process is long-running, and its store makes it correct under replicas (builder review, 2026-11-14)                                                                                                                      |
|  [20]   | Expiry sits in labels and one marked file per thing, swept by `tend`                                                                                                                                                                                                                                                                                                                                                                                       | Labels are fixed at creation, and a lost file fails toward removal (council review, 2026-11-14)                                                                                                                                   |
|  [21]   | One store holds everything stored, generated credentials among them                                                                                                                                                                                                                                                                                                                                                                                        | One owner, one lock, and one key (council review, 2026-11-14)                                                                                                                                                                     |
|  [22]   | A machine holds a fixed baseline, converged over SSH, and sits in one environment                                                                                                                                                                                                                                                                                                                                                                          | No configuration tool is written anew, and the baseline rises with each release (council review, 2026-11-14)                                                                                                                      |
|  [23]   | A rented machine is created through its vendor's provider, and an owned one is reached by `ssh`                                                                                                                                                                                                                                                                                                                                                            | Decision [18] of `BRIEF.md`, and a machine is rented or owned (council review, 2026-11-14)                                                                                                                                        |
|  [24]   | An image is built inside a container from a multi-stage Dockerfile the engine generates in memory per base                                                                                                                                                                                                                                                                                                                                                 | An install made on a Mac is wrong in a Linux image, and decision [06] allows every generated tool file (builder review, 2026-11-14)                                                                                               |
|  [25]   | Each form of a member states its own resources and procedures, against a trait drivers implement                                                                                                                                                                                                                                                                                                                                                           | A vendor database has no exec, and an operator runs its own upgrade (builder review, 2026-11-14)                                                                                                                                  |
|  [26]   | `scheduling` is one field of an environment, `'machine'` or `'cluster'`, and each self-hosted member has a form per value                                                                                                                                                                                                                                                                                                                                  | Adding a cluster to a model shaped without one is a refactor, and building its driver late is not (owner, 2026-11-14)                                                                                                             |
|  [27]   | Every category names its default member, and no default waits on a measurement                                                                                                                                                                                                                                                                                                                                                                             | A bare request is always valid (owner, 2026-11-14)                                                                                                                                                                                |
|  [28]   | Object storage defaults to SeaweedFS, with RustFS and Garage as members                                                                                                                                                                                                                                                                                                                                                                                    | Apache-2.0 and established, where RustFS reached 1.0 on 2026-09-16 and Garage lacks S3 calls (builder review, 2026-11-14)                                                                                                         |
|  [29]   | A queue defaults to PostgreSQL as a share on the environment's instance, and a stream to Valkey streams as an instance of its own                                                                                                                                                                                                                                                                                                                          | A cache evicts, and a queue needs no server of its own (builder review, 2026-11-14)                                                                                                                                               |
|  [30]   | Traefik is the default reverse proxy, configured through files the engine writes                                                                                                                                                                                                                                                                                                                                                                           | Labels are fixed for a container's life and blind across machines (builder review, 2026-11-14)                                                                                                                                    |
|  [31]   | Identity has no member and telemetry stores in ClickHouse, both outside the first build                                                                                                                                                                                                                                                                                                                                                                    | Identity has no researched pick, and ClickHouse is the analytical member (builder review, 2026-11-14)                                                                                                                             |
|  [32]   | A category states its share kind and property vocabulary, a member its options, pin, and forms, and a form everything else                                                                                                                                                                                                                                                                                                                                 | Each level owns what varies with it (builder review, 2026-11-14)                                                                                                                                                                  |
|  [33]   | A share is reconciled by a procedure: observe, create, retire                                                                                                                                                                                                                                                                                                                                                                                              | It sits inside a running server, drifts, and carries no label (builder review, 2026-11-14)                                                                                                                                        |
|  [34]   | A member's first cluster form is its plain image as a StatefulSet, and an operator form is a later form                                                                                                                                                                                                                                                                                                                                                    | Exec and copy still work, as score-k8s does (builder review, 2026-11-14)                                                                                                                                                          |
|  [35]   | A cluster is K3s the product installs, with `servers` named by the environment, an even count refused, and no cluster shared by two environments                                                                                                                                                                                                                                                                                                           | A machine is in one environment, and a control plane needs a quorum (builder review, 2026-11-14)                                                                                                                                  |
|  [36]   | Under a cluster an environment's `on` is refused, and `on` of a thing and a `place` row are a required node constraint                                                                                                                                                                                                                                                                                                                                     | A plan cannot verify a preference (builder review, 2026-11-14)                                                                                                                                                                    |
|  [37]   | A daemon under a cluster stays a systemd unit on the node its `on` names                                                                                                                                                                                                                                                                                                                                                                                   | A daemon has a command and no image, and a K3s node runs systemd (builder review, 2026-11-14)                                                                                                                                     |
|  [38]   | Under a cluster `restart: 'never'` and `'on-failure'`, `attempts`, a `stop.signal`, and `ephemeral` and `expiring` lifetimes are refused by name                                                                                                                                                                                                                                                                                                           | A workload controller honors none of them (builder review, 2026-11-14)                                                                                                                                                            |
|  [39]   | A cluster's baseline holds cert-manager, a storage class, and a registry                                                                                                                                                                                                                                                                                                                                                                                   | Gateway API listeners, volume claims, and nodes with no Docker daemon need them (builder review, 2026-11-14)                                                                                                                      |
|  [40]   | `replicas` is a field of a process row, and replicas of a routed process on two machines are refused under `'machine'`                                                                                                                                                                                                                                                                                                                                     | Replicas on plain machines need no scheduler, and one proxy per machine routes to its own machine (builder review, 2026-11-14)                                                                                                    |
|  [41]   | Every app image is a registry reference by digest, tunnelled over SSH under `'machine'` and an account resource under `'cluster'`                                                                                                                                                                                                                                                                                                                          | No account resource is needed for machines, and a node cannot load an image (builder review, 2026-11-14)                                                                                                                          |
|  [42]   | A release is replaced by start, health gate, switch, drain, stop, with stop-first for a host-port holder and a single holder of a volume                                                                                                                                                                                                                                                                                                                   | Kamal's and Uncloud's proven rules (builder review, 2026-11-14)                                                                                                                                                                   |
|  [43]   | Docker is installed by its own convenience script at a pinned version, on machines and on a Linux developer computer                                                                                                                                                                                                                                                                                                                                       | Kamal, Coolify, Dokploy, and Uncloud do so (builder review and owner, 2026-11-14)                                                                                                                                                 |
|  [44]   | An account's private network is an optional value, and cross-machine placement without one is refused                                                                                                                                                                                                                                                                                                                                                      | Machines are reachable at a public address, and parts are not exposed on one (builder review, 2026-11-14)                                                                                                                         |
|  [45]   | The file form of the store serves `local` alone                                                                                                                                                                                                                                                                                                                                                                                                            | A CI run that applies on merge holds no file from a person's home (builder review, 2026-11-14)                                                                                                                                    |
|  [46]   | Docker objects carry a project label, a frozen config hash, and an image-digest label                                                                                                                                                                                                                                                                                                                                                                      | Compose's proven model (builder review, 2026-11-14)                                                                                                                                                                               |
|  [47]   | `ready` by `{ http }` and `{ tcp }` is probed by a helper container the engine runs in the probed container's network namespace                                                                                                                                                                                                                                                                                                                            | A probe through a published port passes with nothing listening, and the helper needs nothing of the image (owner, on `research/ready-probes.md` and `research/reachability.md`, 2026-11-24)                                       |
|  [48]   | Under Docker `start: 'boot'` requires `restart: 'always'`, a container's default                                                                                                                                                                                                                                                                                                                                                                           | Docker has one setting for both (builder review, 2026-11-14)                                                                                                                                                                      |
|  [49]   | `tend` is a timer the supervisor driver writes, outside the daemon kind                                                                                                                                                                                                                                                                                                                                                                                    | A daemon has no schedule field, and a native timer catches up a missed run (builder review, 2026-11-14)                                                                                                                           |
|  [50]   | An expiring thing is renewed by an act through the engine or by a change in its network counters between two sweeps                                                                                                                                                                                                                                                                                                                                        | Both are read with no agent inside the container (builder review, 2026-11-14)                                                                                                                                                     |
|  [51]   | A sandbox is an application container, on this computer unless `on` names a machine                                                                                                                                                                                                                                                                                                                                                                        | One part or one image per sandbox (builder review, 2026-11-14)                                                                                                                                                                    |
|  [52]   | A development part is a container ephemeral to its session over a kept volume                                                                                                                                                                                                                                                                                                                                                                              | Aspire's default (builder review, 2026-11-14)                                                                                                                                                                                     |
|  [53]   | Reconciliation is push                                                                                                                                                                                                                                                                                                                                                                                                                                     | Every deploy peer read pushes, and `tend` runs on each host (builder review, 2026-11-14)                                                                                                                                          |
|  [54]   | A stateful instance whose machine or form changes with no move stated is refused                                                                                                                                                                                                                                                                                                                                                                           | A changed row moves no data (builder review, 2026-11-14)                                                                                                                                                                          |
|  [55]   | One detached engine process per user owns fixture and ephemeral cleanup, with `AutoRemove` and `tend` behind it                                                                                                                                                                                                                                                                                                                                            | A cleanup owner inside its caller's process tree dies with it (builder review, 2026-11-14)                                                                                                                                        |
|  [56]   | A PostgreSQL fixture is a fresh database per test on one server per run, and a container per scope by `instance: 'own'`                                                                                                                                                                                                                                                                                                                                    | Encore's mechanism, with a container for tests that control a server (builder review, 2026-11-14)                                                                                                                                 |
|  [57]   | An accessor's `fixtures` hold the declared part value                                                                                                                                                                                                                                                                                                                                                                                                      | A test in any language starts a fixture without running the definition (builder review, 2026-11-14)                                                                                                                               |
|  [58]   | A writer states a held major on an instance, and a plan stops when the catalog's major moves past it                                                                                                                                                                                                                                                                                                                                                       | The one place consumer code names a version (builder review, 2026-11-14)                                                                                                                                                          |
|  [59]   | A major upgrade with no `backup` target is refused, and the catalog keeps an image of each major it can upgrade from                                                                                                                                                                                                                                                                                                                                       | An upgrade carries risk, and a conversion needs the old major's files (builder review, 2026-11-14)                                                                                                                                |
|  [60]   | Database structure is a folder of SQL a request names, and a change that loses data needs its hazard kind allowed as a committed value                                                                                                                                                                                                                                                                                                                     | The diff tool takes SQL, and delivery stays one merge (builder review, 2026-11-14)                                                                                                                                                |
|  [61]   | Structure changes that add precede a release, and changes that remove follow the stop of the old one                                                                                                                                                                                                                                                                                                                                                       | An old release still reads what a removal drops (builder review, 2026-11-14)                                                                                                                                                      |
|  [62]   | Base backups run from a timer per stateful instance, with the backup tool's verify after each                                                                                                                                                                                                                                                                                                                                                              | The engine is no resident watcher (builder review, 2026-11-14)                                                                                                                                                                    |
|  [63]   | PostgreSQL extensions act at three levels, memory tuning is computed at container start, and transport between containers is TCP with SCRAM                                                                                                                                                                                                                                                                                                                | Pigsty's split, pure resolving, and Aspire's transport (builder review, 2026-11-14)                                                                                                                                               |
|  [64]   | The PostgreSQL member uses no outside tool where the server does the job, and four tools elsewhere: pgmq, pgschema, pgBackRest, PgBouncer                                                                                                                                                                                                                                                                                                                  | PostgreSQL 19 has no pooler, queue, scheduler, or DDL export (owner and research, 2026-11-14)                                                                                                                                     |
|  [65]   | An app's source is its project folder on a named base, `build`, `cache`, and `env` are its settings, and `image` is the one escape                                                                                                                                                                                                                                                                                                                         | A base knows its ecosystem, and a project states the rest as plain configuration (builder review and owner, 2026-11-14)                                                                                                           |
|  [66]   | A build's input is the working tree as Git would commit it, written as one Git tree object whose id names it                                                                                                                                                                                                                                                                                                                                               | A person builds what they see, and a laptop and CI agree by construction (build-input research, 2026-11-14)                                                                                                                       |
|  [67]   | An image is built for its machine's architecture, on a daemon of that architecture, never by emulation                                                                                                                                                                                                                                                                                                                                                     | Architecture-specific stages need a native daemon (builder review, 2026-11-14)                                                                                                                                                    |
|  [68]   | A rebuild is decided by a hash over the tree ids of an app's paths, its generated Dockerfile, and its base pins, carried as a label                                                                                                                                                                                                                                                                                                                        | Git hashed every file, and identical builds can differ in digest (build-input research, 2026-11-14)                                                                                                                               |
|  [69]   | `rust` is a base in the first build                                                                                                                                                                                                                                                                                                                                                                                                                        | Owner, 2026-11-14                                                                                                                                                                                                                 |
|  [70]   | Worker sources are `queue`, `stream`, and `schedule`, and `memory()` returns a queue with no store                                                                                                                                                                                                                                                                                                                                                         | No worker library has an HTTP listener as a source (builder review, 2026-11-14)                                                                                                                                                   |
|  [71]   | `schedule(cron, { into })` enqueues into its worker's own queue, deduplicated per time slot by the store, in UTC                                                                                                                                                                                                                                                                                                                                           | Correct under replicas with no knowledge of replicas (builder review, 2026-11-14)                                                                                                                                                 |
|  [72]   | A stream worker's name is its consumer group, with its position and a lease key in the store, and one worker reads one queue                                                                                                                                                                                                                                                                                                                               | One reader needs a mechanism (builder review, 2026-11-14)                                                                                                                                                                         |
|  [73]   | A payload is JSON on the wire with no schema across languages                                                                                                                                                                                                                                                                                                                                                                                              | No peer publishes one (builder review, 2026-11-14)                                                                                                                                                                                |
|  [74]   | A vendor's credential is held under its provider's own variable name in the account's secret store                                                                                                                                                                                                                                                                                                                                                         | No second name to keep (builder review, 2026-11-14)                                                                                                                                                                               |
|  [75]   | A category no vendor offers under `hosting: 'vendor'` is refused, and a hosted form takes integrated options alone                                                                                                                                                                                                                                                                                                                                         | A plan states what it cannot do (builder review, 2026-11-14)                                                                                                                                                                      |
|  [76]   | Response caching and composed parts are outside the first build                                                                                                                                                                                                                                                                                                                                                                                            | Traefik's side rests on an experimental plugin, and a composed part lacks upgrade and backup logic (builder review, 2026-11-14)                                                                                                   |
|  [77]   | The workflow file is written by `generate` and guarded by the plan run's stale check                                                                                                                                                                                                                                                                                                                                                                       | One generated file, kept current as accessor files are (builder review, 2026-11-14)                                                                                                                                               |
|  [78]   | The snapshot is written in process with `gix`, and `git2` and the `ignore` crate are not used for it                                                                                                                                                                                                                                                                                                                                                       | `git2` runs no external filter, and `ignore` drops tracked files an ignore pattern matches (build-input research, 2026-11-14)                                                                                                     |
|  [79]   | `plan` and `apply` state the revision and each uncommitted and untracked file of a build with its size, and refuse none of them                                                                                                                                                                                                                                                                                                                            | Nothing is left out in silence (build-input research, 2026-11-14)                                                                                                                                                                 |
|  [80]   | Inside an app's paths, a large-file-storage path and a submodule the builder cannot reach or that holds uncommitted work are refused by name                                                                                                                                                                                                                                                                                                               | A pointer file is built in its place, and a submodule is fetched from its own remote (build-input research, 2026-11-14)                                                                                                           |
|  [81]   | An app's paths are every manifest of the workspace, its root files, and the closure's source, or the workspace under `build`                                                                                                                                                                                                                                                                                                                               | A workspace needs each member's manifest, and the engine cannot know what a stated command reads (build-input research, 2026-11-14)                                                                                               |
|  [82]   | pnpm and Cargo closures are read from manifests, and uv and .NET closures by their own tool in a container of that base                                                                                                                                                                                                                                                                                                                                    | A deploying computer and a CI runner hold Docker and Git alone, and each reading is exact (build-input research, 2026-11-14)                                                                                                      |
|  [83]   | A builder fetches the snapshot with Git from a ref the deploying computer serves, and a generated Dockerfile copies source after the install                                                                                                                                                                                                                                                                                                               | What is built is what is named, and a kept repository makes a later fetch small (build-input research, 2026-11-14)                                                                                                                |
|  [84]   | An image carries its revision, its snapshot's tree id, and whether uncommitted work entered, with a snapshot commit under a ref                                                                                                                                                                                                                                                                                                                            | `git show` gives back exactly what was built (build-input research, 2026-11-14)                                                                                                                                                   |
|  [85]   | A folder that is no Git repository is walked under its ignore files into a repository the engine keeps, with no revision                                                                                                                                                                                                                                                                                                                                   | An input has a name with Git or without it (build-input research, 2026-11-14)                                                                                                                                                     |
|  [86]   | The product knows bases and nothing else of a consumer's build: it detects no workspace tool, reads no file of one, and asks none for its inputs                                                                                                                                                                                                                                                                                                           | A build is what each project configures (owner, 2026-11-14)                                                                                                                                                                       |
|  [87]   | The snapshot is limited by Git pathspecs to the paths builds need                                                                                                                                                                                                                                                                                                                                                                                          | A file outside every app's paths is never read, hashed, or stored (build-input research, 2026-11-14)                                                                                                                              |
|  [88]   | Where an app states `build`, any change in the snapshot runs its build, and a release follows only where the built image's content differs                                                                                                                                                                                                                                                                                                                 | The engine cannot know what a stated command reads, and `cache` folders keep such a build short (build-input research, 2026-11-14)                                                                                                |
|  [89]   | Which files reach an image is each base's own packaging rule                                                                                                                                                                                                                                                                                                                                                                                               | Each ecosystem states it (build-input research, 2026-11-14)                                                                                                                                                                       |
|  [90]   | In a Jujutsu workspace the snapshot is the tree of its working-copy commit                                                                                                                                                                                                                                                                                                                                                                                 | That tree keeps a user's own tracking settings (build-input research, 2026-11-14)                                                                                                                                                 |
|  [91]   | Git is on the deploying computer and in a machine's baseline                                                                                                                                                                                                                                                                                                                                                                                               | A builder fetches with it, and equal snapshots give equal `COPY` keys on any client (build-input research, 2026-11-14)                                                                                                            |
|  [92]   | A name a writer chooses is a lowercase letter, then lowercase letters, digits, and inner hyphens, 63 characters at most                                                                                                                                                                                                                                                                                                                                    | It becomes a host name of a route, a unit name, and a label, and this rule is the one all three accept (phase 01, 2026-11-24)                                                                                                     |
|  [93]   | A document states the release that printed it as `schema`, and the engine refuses any release but its own                                                                                                                                                                                                                                                                                                                                                  | The engine arrives inside the declaring package at one version, and nothing is written for an older one (phase 01, 2026-11-24)                                                                                                    |
|  [94]   | A retry delay is one second for a first failure, doubles with each attempt, and stops at `cap`, with no jitter                                                                                                                                                                                                                                                                                                                                             | Temporal's and backon's schedule, and `concurrency` caps retries that reach a failing dependency at once (phase W1, 2026-11-24)                                                                                                   |
|  [95]   | `attempts` counts every delivery, a requested retry among them, and work that fails without retry or uses its attempts goes to its `dead` place                                                                                                                                                                                                                                                                                                            | The attempt is the store's own read count, and failed work stays readable (phase W1, 2026-11-24)                                                                                                                                  |
|  [96]   | A worker that states no `retry` takes 5 attempts, a cap of 5 minutes, and `dead: 'keep'`                                                                                                                                                                                                                                                                                                                                                                   | The values of the one sketch that states them, so a bare worker is valid (phase W1, 2026-11-24)                                                                                                                                   |
|  [97]   | A queue lease lasts 30 seconds and is renewed at half its length while a handler runs, never after that handler's `timeout`                                                                                                                                                                                                                                                                                                                                | BullMQ's schedule, and a crashed process returns its work within one lease (phase W1, 2026-11-24)                                                                                                                                 |
|  [98]   | A cron expression has five fields, no seconds, and a schedule enqueues only its newest slot at or before now, named by the slot's instant in UTC                                                                                                                                                                                                                                                                                                           | Catch-up of missed slots is undrawn, and the store dedups by that name (phase W1, 2026-11-24)                                                                                                                                     |
|  [99]   | A document holds what its writer stated and no default, and the resolver applies each default                                                                                                                                                                                                                                                                                                                                                              | A default depends on what a thing is and where it runs, which a document alone does not say (phase 03, 2026-11-24)                                                                                                                |
| [100]   | An identity is `<kind>:<name>` for each thing a writer names, and a request states a name only where it is shared                                                                                                                                                                                                                                                                                                                                          | The kind is part of an identity's type, and an unnamed request is found by its app and key (phase 03, 2026-11-24)                                                                                                                 |
| [101]   | A value with forms is tagged by its builder's name: a bare word where the form takes no field, else one key holding its fields                                                                                                                                                                                                                                                                                                                             | A refused field keeps its exact path, and unknown keys are refused in every form (phase 03, 2026-11-24)                                                                                                                           |
| [102]   | A time is text jiff reads, friendly or ISO 8601, and a size is text bytesize reads, SI or IEC, and both are above zero                                                                                                                                                                                                                                                                                                                                     | One crate owns each grammar, and no field has a meaning for zero (phase 03, 2026-11-24)                                                                                                                                           |
| [103]   | A source and a request are values with forms like any other, and `build`, `cache`, and `env` belong to `node`, `python`, `dotnet`, and `rust`                                                                                                                                                                                                                                                                                                              | One tagging rule serves the whole document, and `files` and `image` run no build of their own (phase 03, 2026-11-24)                                                                                                              |
| [104]   | A key of `needs` or `settings` is a letter, then letters and digits, and a key of `processes` is a name                                                                                                                                                                                                                                                                                                                                                    | A key becomes a variable name, and a process becomes a container name (phase 03, 2026-11-24)                                                                                                                                      |
| [105]   | A setting's value is text, and `setting` requires its default                                                                                                                                                                                                                                                                                                                                                                                              | It reaches a process as one environment variable, and a bare app is valid in every environment (phase 03, 2026-11-24)                                                                                                             |
| [106]   | The catalog and the resolver hold data alone, and the traits of procedures enter with the executor that calls them                                                                                                                                                                                                                                                                                                                                         | A type enters with its consumer, and no procedure runs before a driver exists (phase 04, 2026-11-24)                                                                                                                              |
| [107]   | Readiness, share kind, property vocabulary, and forms are data a member states, and readiness is a `ready` value                                                                                                                                                                                                                                                                                                                                           | The resolver reads each, and a start gate is one value for a part and for a container (phase 04, 2026-11-24)                                                                                                                      |
| [108]   | The resolver takes the operating system of this computer as a value, and returns a value known only at apply as a typed reference                                                                                                                                                                                                                                                                                                                          | It reads no variable, and a password or an address is never text in its result (phase 04, 2026-11-24)                                                                                                                             |
| [109]   | A derived instance is one per category and member in an environment, and a queue's share sits on that environment's PostgreSQL instance                                                                                                                                                                                                                                                                                                                    | Valkey serves a cache and a stream as two instances from one pin, and a queue has no server of its own (phase 04, 2026-11-24)                                                                                                     |
| [110]   | Under `hosting: 'vendor'` a requested category with no vendor form is refused, and a sole form is taken only where a member has no placed form                                                                                                                                                                                                                                                                                                             | A plan states what it cannot do, and an embedded member runs inside its app under either word (phase 04, 2026-11-24)                                                                                                              |
| [111]   | A share's name derives from its app and key or from its shared name, and a name past its member's limit is refused by name                                                                                                                                                                                                                                                                                                                                 | pgmq refuses a queue name over 47 characters, and PostgreSQL cuts an identifier at 63 bytes in silence (phase 04, 2026-11-24)                                                                                                     |
| [112]   | A declared container is stable unless it states a lifetime, and an ephemeral container starts by a stated act alone and never restarts                                                                                                                                                                                                                                                                                                                     | Its row of section 08.2 is the sandbox's, since removal at stop excludes a restart and a start at boot (phase 04, 2026-11-24)                                                                                                     |
| [113]   | State units enter with the planner, and the resolver returns the resources of each environment                                                                                                                                                                                                                                                                                                                                                             | A unit is what one plan can change, which no code reads before a plan exists (phase 04, 2026-11-24)                                                                                                                               |
| [114]   | A message between the worker core and a binding is one JSON value, tagged as a value with forms is, and a payload sits in it as JSON the core never reads                                                                                                                                                                                                                                                                                                  | Each runtime the core reaches holds a JSON codec, and a payload is JSON on the wire (phase W1, 2026-11-24)                                                                                                                        |
| [115]   | An envelope holds its id as text the store issued, its attempt, its enqueued time, its headers as text by name, and its payload                                                                                                                                                                                                                                                                                                                            | A `bigint` id can pass the largest whole number a JavaScript number holds exactly, and a Valkey stream id is text (phase W1, 2026-11-24)                                                                                          |
| [116]   | A poll returns work, a cancel of one id by `timeout` or `shutdown`, or a shutdown, which is the last result it returns                                                                                                                                                                                                                                                                                                                                     | A handler learns why it is cancelled, and a stopped worker hands out nothing more (phase W1, 2026-11-24)                                                                                                                          |
| [117]   | Shutdown hands out no new work at once, renews each running lease through the grace period, then cancels what still runs and releases its lease                                                                                                                                                                                                                                                                                                            | Work in progress finishes where it can, and cancelled work returns to another reader at once (phase W1, 2026-11-24)                                                                                                               |
| [118]   | Each language's `run` listens for `TERM` and `INT` through its own runtime and asks the core to shut down, and the core installs no signal handler                                                                                                                                                                                                                                                                                                         | A core that listens through tokio keeps `SIGINT` from its host for the life of the process (phase W1, 2026-11-24)                                                                                                                 |
| [119]   | A time in a message is the text its writer stated, read by the core as a document's is                                                                                                                                                                                                                                                                                                                                                                     | One grammar serves every language, and no binding parses a time (phase W1, 2026-11-24)                                                                                                                                            |
| [120]   | A share is identified by its owner, `<app>.<key>` or its shared name, and a member's limit of length is measured on that text                                                                                                                                                                                                                                                                                                                              | A name holds no `.`, so that text is unique, and how a member spells it inside its server enters with its form (phase 04, 2026-11-24)                                                                                             |
| [121]   | A queue requested where no app requests a database still derives the environment's PostgreSQL instance, with that queue as its one share                                                                                                                                                                                                                                                                                                                   | A queue has no server of its own (phase 04, 2026-11-24)                                                                                                                                                                           |
| [122]   | The PostgreSQL queue is pgmq as an extension with four pieces of this product's own beside it: a key index, a slot table, statements fenced by the read count, and grants                                                                                                                                                                                                                                                                                  | pgmq has no setting for a dedup key, a slot, a fenced lease, or grants, and each piece held on 19.0 (owner, on `research/queue-store.md` and `research/queue-alternatives.md`, 2026-11-24)                                        |
| [123]   | Finished and dead work is kept by age on pgmq's archive alone, through pg_partman 5.5.1 or later, and a queue's own table is never partitioned                                                                                                                                                                                                                                                                                                             | A partitioned queue refuses the key index, and its retention deleted waiting work in a trial (owner, 2026-11-24)                                                                                                                  |
| [124]   | The engine reaches a rootful Docker as a member of the `docker` group: one sudo step installs and adds the user, `sg docker` serves until the next login, and a machine's connection is opened again                                                                                                                                                                                                                                                       | Rootless Docker refuses ports under 1024, drops limits, and hides client addresses, and no deploy peer supports it (owner, on `research/docker-access.md`, 2026-11-24)                                                            |
| [125]   | The engine's Docker is derived from the computer alone, its own Colima guest on a Mac and the system's rootful daemon on Linux, installed where absent, and no `DOCKER_HOST` or context is read                                                                                                                                                                                                                                                            | A daemon taken from a caller's environment moves between commands, so containers are made twice and `local.docker` applies on some days alone (owner, 2026-11-24)                                                                 |
| [126]   | A slot of a document that takes a vendor's or a member's value is a plain enum of its forms, tagged as decision [101] states, in crate `document` above `catalog` and `providers`                                                                                                                                                                                                                                                                          | Only a closed enum keeps a refused field's path and lets the gate refuse two forms with one tag, and option types stay in their owner's file (owner, on `research/option-types.md` and `research/declaring-forms.md`, 2026-11-24) |
| [127]   | A setting passed to a build's `env` is the value its app's `settings` holds, and the `app` builder prints the key that value sits under                                                                                                                                                                                                                                                                                                                    | A reference is a value, and one value found by identity reads alike in TypeScript, Python, and C# (phase 03, 2026-11-24)                                                                                                          |
| [128]   | Work is cancelled at the instant its `timeout` ends, and is visible at the instant its delay or its lease ends                                                                                                                                                                                                                                                                                                                                             | One comparison serves the renewal schedule, a delay, and a lease (phase W2, 2026-11-24)                                                                                                                                           |
| [129]   | A renew, a complete, and a removal name a lease by its message's id and attempt, and one that names a lease another reader replaced changes nothing and returns nothing                                                                                                                                                                                                                                                                                    | The read count is the fence in every store, and a late handler has no error to act on (phase W2, 2026-11-24)                                                                                                                      |
| [130]   | A holder whose lease ended completes its work for as long as no other reader took it                                                                                                                                                                                                                                                                                                                                                                       | Its attempt is still the newest, as the PostgreSQL store's read count holds (phase W2, 2026-11-24)                                                                                                                                |
| [131]   | A key is free once its message is completed or dead                                                                                                                                                                                                                                                                                                                                                                                                        | A finished message leaves the queue's table, where the key's index sits (phase W2, 2026-11-24)                                                                                                                                    |
| [132]   | `types` keeps what `catalog` or `providers` name: names, identities, `Keep` and its parts, `Lifetime`, `Renew`, `Command`, `Duration`, `Size`, `Refusal`, `Rule`, `Field`, `Supervisor`, `Unbaked`                                                                                                                                                                                                                                                         | `catalog` and `providers` sit below `document`, a form states readiness as a `ready` value, and an option type refuses a value with `Refusal::Value` (phase 03, 2026-11-24)                                                       |
| [133]   | Crate `document` takes `Document`, `Schema`, `decoded`, `DocumentError`, `App`, `Source`, `Request`, `Setting`, `Process`, `Queue`, `Image`, `Reference`, and each rule across fields                                                                                                                                                                                                                                                                      | `DocumentError` is the error of `decoded` and each crate has one error type, and `Schema` moves with `ENGINE` (phase 03, 2026-11-24)                                                                                              |
| [134]   | `Local`, `Docker`, `DockerStart`, `Container`, `Daemon`, `Binary`, `Scope`, `Limits`, and `Logs` move to `document` with their rules                                                                                                                                                                                                                                                                                                                       | Only the document and the resolver read them, and rules across fields run in one pass after decode (phase 03, 2026-11-24)                                                                                                         |
| [135]   | `Base`, `Package`, `Dotnet`, `Crate`, and `Files` sit in `catalog/src/bases.rs` until a base gains its pin file and Dockerfile generator, and `Source` names `catalog::Base` and `catalog::Files`                                                                                                                                                                                                                                                          | Each base owns its option types in `catalog`, `Files.from` holds a `Base`, and rule [12] of `STANDARD.md` keeps out folders of one-type files (phase 03, 2026-11-24)                                                              |
| [136]   | `Postgres`, the options of a request, and `Structure` sit in `catalog/src/relational_database/postgres.rs`, and `Request::Postgres` in `document` names that type                                                                                                                                                                                                                                                                                          | A member owns its option types in its own file, which returns with them (phase 03, 2026-11-24)                                                                                                                                    |
| [137]   | Each category's property vocabulary is data of `catalog`, which the variable rule in `document` reads, and `document` holds no list of properties                                                                                                                                                                                                                                                                                                          | A category states its property vocabulary, and the move puts the rule above `catalog` (phase 03, 2026-11-24)                                                                                                                      |
| [138]   | `Forms`, the trait that reads a value of a bare word or one key, and `Formed`, its field conversion, stay in `types` and are public                                                                                                                                                                                                                                                                                                                        | `Ready` in `types` and `Structure` in `catalog` read through them, and `document` reads `Source` and `Request` through them (phase 03, 2026-11-24)                                                                                |
| [139]   | The move into `document` is tested by `zirbana.schema.json`, every golden document, and each generated module left unchanged, with the census changed in the same commit                                                                                                                                                                                                                                                                                   | A move adds no shape, and `xtask` derives the description from the same types under a new path (phase 03, 2026-11-24)                                                                                                             |
| [140]   | Each vendor's option types sit in `providers/src/<vendor>.rs`, each with a schema name of vendor and type (`HetznerServer`) through `#[schemars(rename)]` and a Rust name like `hetzner::Server`                                                                                                                                                                                                                                                           | `schemars` numbers a repeated name, each generator prints a `$defs` name as a type name, and `module_name_repetitions` refuses `hetzner::HetznerServer` (phase 03, 2026-11-24)                                                    |
| [141]   | `Kind` gains `Machine` and `Environment`, and a machine is `machine:<name>` and an environment `environment:<name>`, each unique in the backend                                                                                                                                                                                                                                                                                                            | A writer names both, and a machine sits in one environment (phase 03, 2026-11-24)                                                                                                                                                 |
| [142]   | A zone is `zone:<domain>` under a rule of its own: labels joined by `.`, each a lowercase letter or digit, then lowercase letters, digits, and inner hyphens, 63 characters at most, 253 in all                                                                                                                                                                                                                                                            | A domain is the one text a zone holds, and it fails the name rule by its `.` and by a label that opens with a digit (phase 03, 2026-11-24)                                                                                        |
| [143]   | An instance is `instance:<name>`, unique in its environment, and its part is no part of its identity                                                                                                                                                                                                                                                                                                                                                       | An identity is `<kind>:<name>`, and environments own instances (phase 03, 2026-11-24)                                                                                                                                             |
| [144]   | A container and a daemon are unique in their environment, `local` counting as one, and two environments can each hold `container:<name>`                                                                                                                                                                                                                                                                                                                   | A daemon's label holds its environment, and a machine sits in one environment (phase 03, 2026-11-24)                                                                                                                              |
| [145]   | An environment named `local` is refused at check by name                                                                                                                                                                                                                                                                                                                                                                                                   | Its daemons would take the labels the daemons of `local` hold (phase 03, 2026-11-24)                                                                                                                                              |
| [146]   | A route, a place row, and a set row hold no identity, and a refusal names a row by the fields that make it                                                                                                                                                                                                                                                                                                                                                 | A writer names none of them (phase 03, 2026-11-24)                                                                                                                                                                                |
| [147]   | An environment's `machines` holds each machine value whole, and `on`, `servers`, `place`, and every other field that names a machine holds its identity                                                                                                                                                                                                                                                                                                    | A machine sits in one environment, its environment's list is its one home, and no kernel code collects values across fields (owner direction and phase 03, 2026-11-24)                                                            |
| [148]   | A machine holds `id` and `capacity`, the vendor value or `ssh` value its builder takes second                                                                                                                                                                                                                                                                                                                                                              | `form` names a part's form, and one concept takes one word (phase 03, 2026-11-24)                                                                                                                                                 |
| [149]   | Builders of the environment slice sit in module `zirbana`, each taking by position what its sketch passes by position: `machine`, `environment`, `ssh`, `instance`, `place`, `route`, and `set`                                                                                                                                                                                                                                                            | The sketches import every kernel builder from `zirbana`, and a vendor alone has a module of its own (phase 03, 2026-11-24)                                                                                                        |
| [150]   | A process reference prints `{ "app": "app:<name>", "process": "<name>" }`, which `place` and `route` read from a reference the `app` builder attaches to each process row outside what it prints                                                                                                                                                                                                                                                           | The row a writer passes holds neither its app nor its name, and a process name as text loses the compiler's check (phase 03, 2026-11-24)                                                                                          |
| [151]   | A route's target is a process reference or a container's identity, decoded by one visitor that reads text as the container and a map as the process, each field's path kept                                                                                                                                                                                                                                                                                | An untagged enum loses the field's path (phase 03, 2026-11-24)                                                                                                                                                                    |
| [152]   | `set(app, values)` prints `{ "app": "app:<name>", "values": {...} }`, text by setting key, one row per app, and check refuses a key the app lacks, a `secret()` key, and a second row                                                                                                                                                                                                                                                                      | A setting's value is text, and a secret is never written in code (phase 03, 2026-11-24)                                                                                                                                           |
| [153]   | `serves` holds each app as its identity and each named request as the value `needs` prints for it                                                                                                                                                                                                                                                                                                                                                          | A named request has no identity, and its value is what names it in every app (phase 03, 2026-11-24)                                                                                                                               |
| [154]   | `Container` and `Daemon` each gain `on`, and `on` in `local` is refused at check by name                                                                                                                                                                                                                                                                                                                                                                   | One shape a consumer states is one type (phase 03, 2026-11-24)                                                                                                                                                                    |
| [155]   | A daemon with no `on` in an environment whose `scheduling` is `'cluster'` is refused at check by name                                                                                                                                                                                                                                                                                                                                                      | An environment's `on` is refused under a cluster, and a daemon is a unit on one node (phase 03, 2026-11-24)                                                                                                                       |
| [156]   | `hosting` is `'self'` or `'vendor'` and `scheduling` `'machine'` or `'cluster'`, each absent when unstated, and the shape accepts `'cluster'`, which a plan refuses until the cluster step                                                                                                                                                                                                                                                                 | A document holds what its writer stated, and the schema holds `'cluster'` from the first build (phase 03, 2026-11-24)                                                                                                             |
| [157]   | A rule runs at check where it reads only what a writer stated, and in the resolver where it reads a default                                                                                                                                                                                                                                                                                                                                                | The resolver applies each default, and check runs before resolve and fails a plan with its refusal (phase 03, 2026-11-24)                                                                                                         |
| [158]   | Check refuses a machine in two environments, a machine `on`, `servers`, or `place` names outside its environment's `machines`, an even count of `servers`, and `servers` under a stated `'machine'`                                                                                                                                                                                                                                                        | Each reads only what its writer stated (phase 03, 2026-11-24)                                                                                                                                                                     |
| [159]   | Check refuses an environment's `on` and an `ephemeral` or `expiring` lifetime under a stated `'cluster'`, one form or member builder twice in one list, and one instance identity twice                                                                                                                                                                                                                                                                    | Each reads only what its writer stated (phase 03, 2026-11-24)                                                                                                                                                                     |
| [160]   | Check refuses an app in `apps`, `set`, or `serves` the backend does not declare, and a place row whose app `apps` leaves out or whose process its app does not declare                                                                                                                                                                                                                                                                                     | Each reads only what its writer stated (phase 03, 2026-11-24)                                                                                                                                                                     |
| [161]   | Check refuses a route whose zone `account.zones` lacks, whose container its environment lacks, or whose process has no `port`, and two routes of one zone, host, and path                                                                                                                                                                                                                                                                                  | Each reads only what its writer stated (phase 03, 2026-11-24)                                                                                                                                                                     |
| [162]   | Check refuses an environment with machines and no `store`, and a vendor value or an owned machine with no `secrets`, and each refusal of check is a variant naming its subject                                                                                                                                                                                                                                                                             | Each reads only what its writer stated (phase 03, 2026-11-24)                                                                                                                                                                     |
| [163]   | The resolver refuses several machines under `'machine'` with no `on`, and makes the refusals of decisions [40] and [44]                                                                                                                                                                                                                                                                                                                                    | Each reads a default or a derived route (phase 03, 2026-11-24)                                                                                                                                                                    |
| [164]   | The resolver refuses two forms or two members of one category, and a form or member whose category neither the backend's vendors nor the catalog serve                                                                                                                                                                                                                                                                                                     | Each reads a category (phase 03, 2026-11-24)                                                                                                                                                                                      |
| [165]   | Under a stated `'cluster'` with several machines and no `servers`, the resolver refuses the environment by name                                                                                                                                                                                                                                                                                                                                            | One machine implies `servers`, and no line gives several machines a default (phase 03, 2026-11-24)                                                                                                                                |
| [166]   | An environment can hold no machine, and the resolver refuses each app process or self-hosted part it would place there                                                                                                                                                                                                                                                                                                                                     | Hosted parts need no machine, and app processes run on a machine or a node alone (phase 03, 2026-11-24)                                                                                                                           |
| [167]   | `apps` of an environment is a list of at least one, and an empty list is refused at its path                                                                                                                                                                                                                                                                                                                                                               | An empty list equals one left out and would mean every app (phase 03, 2026-11-24)                                                                                                                                                 |
| [168]   | The category a form value or a member value serves is data of `providers` or `catalog`, and `forms` has no default                                                                                                                                                                                                                                                                                                                                         | The document holds a tag, and the catalog and providers hold what each tag serves (phase 03, 2026-11-24)                                                                                                                          |
| [169]   | A vendor's form value serves one category under that category's interface in place of its member, and an option of that member the form lacks is refused at planning by name                                                                                                                                                                                                                                                                               | A hosted counterpart is any vendor service that speaks the category's protocol (phase 03, 2026-11-24)                                                                                                                             |
| [170]   | A vendor is one of a backend's when a value of its module sits anywhere in the document, and `hosting: 'vendor'` chooses among those alone                                                                                                                                                                                                                                                                                                                 | The resolver reads no secret store (phase 03, 2026-11-24)                                                                                                                                                                         |
| [171]   | `instance` takes no `lifetime`, and an instance's lifetime is the one its act gives                                                                                                                                                                                                                                                                                                                                                                        | A part instance is stable, and removing a stateful row never deletes data (phase 03, 2026-11-24)                                                                                                                                  |
| [172]   | An instance takes `keep`, and its form refuses it where that form is hosted or embedded                                                                                                                                                                                                                                                                                                                                                                    | An instance is the one row a writer states for one running part, and row [05] of section 08.2 gives the stop limit per instance (owner direction and phase 03, 2026-11-24)                                                        |
| [173]   | An instance names its part by the request builder passed uncalled, printed as that builder's word, and serves that category with the member `members` or the catalog gives it                                                                                                                                                                                                                                                                              | The sketch draws it, the category keeps Valkey's cache and stream instances apart, and no member builder takes the name `postgres` (owner direction and phase 03, 2026-11-24)                                                     |
| [174]   | `major` of an instance is a whole number above zero                                                                                                                                                                                                                                                                                                                                                                                                        | No major is zero (phase 03, 2026-11-24)                                                                                                                                                                                           |
| [175]   | `local` keeps `docker`, `containers`, and `daemons`, and `docker` keeps `cpus`, `memory`, and `start`, until a sketch draws another field                                                                                                                                                                                                                                                                                                                  | A shape enters only with a sketch (phase 03, 2026-11-24)                                                                                                                                                                          |
| [176]   | A route's `host` is labels under its zone by the domain label rule, its apex when absent, `path` starts at `/` as a probe's path does, and a route takes no health path or access policy                                                                                                                                                                                                                                                                   | `host: 'search'` is a label, a derived route needs the apex, a process's `ready` holds its health path once, and identity is outside the first build (phase 03, 2026-11-24)                                                       |
| [177]   | `search` of the route sketch in `SHAPE.md` section 03.5 is the container of section 03.4, and the sketch states it under `containers`                                                                                                                                                                                                                                                                                                                      | Composed parts are outside the first build, and a route's container sits in its environment (phase 03, 2026-11-24)                                                                                                                |
| [178]   | A bucket named by `backup` is an account resource the account unit creates at apply, where a person makes the bucket of `store`                                                                                                                                                                                                                                                                                                                            | No unit can create the store its own record sits in, and a backup target is no such store (phase 03, 2026-11-24)                                                                                                                  |
| [179]   | `account` is an object with no builder, and every field of it is optional                                                                                                                                                                                                                                                                                                                                                                                  | The sketch draws an object, and a backend with `local` alone needs no account (phase 03, 2026-11-24)                                                                                                                              |
| [180]   | `account` has no `registry` field until the cluster step, and the shape refuses one                                                                                                                                                                                                                                                                                                                                                                        | A type enters with its consumer, and before that step the plan's refusal of `'cluster'` is the one consumer (phase 03, 2026-11-24)                                                                                                |
| [181]   | Each vendor is module `zirbana/<vendor>` of builders named for their resource: `export const <vendor>` under one `"./*"` export pattern, a module in Python's root `__all__`, a C# static class                                                                                                                                                                                                                                                            | Each peer gives a vendor a module, and no hand-written file changes per vendor (phase 03, 2026-11-24)                                                                                                                             |
| [182]   | A module holds one builder per name, the description reader refuses a repeat, and one builder serves a word and a record of one tag, printing the word when its optional argument is absent                                                                                                                                                                                                                                                                | TypeScript refuses two functions of one name, and the sketches draw `queue()` beside `queue('uploads')` and `cloudflare.r2()` beside a bucket (phase 03, 2026-11-24)                                                              |
| [183]   | A known name that takes any text is its words or text (`'a' \| (string & {})`, `Literal['a'] \| str`, C# `string`), held as written and refused by its vendor alone, at planning                                                                                                                                                                                                                                                                           | `\| string` widens a union to `string` with no completion (phase 03, 2026-11-24)                                                                                                                                                  |
| [184]   | Each vendor's known names are data of its file in `providers`, read from that vendor's own list on the date of its slice                                                                                                                                                                                                                                                                                                                                   | A resolver reads no network (phase 03, 2026-11-24)                                                                                                                                                                                |
| [185]   | `hetzner.server({ size, region })` takes a required `size` and an optional `region` as known names, mapped to `server_type` and `location`, with its machine's name as `name` and no other field                                                                                                                                                                                                                                                           | Hetzner requires a plan and computes a location, the product's words differ from the vendor's, and a machine's baseline is the product's (phase 03, 2026-11-24)                                                                   |
| [186]   | `ssh({ host, user })` sits in module `zirbana` with tag `ssh`, `host` an IP address or a host name by the domain label rule, and `user` optional, `root` when absent, with no other field                                                                                                                                                                                                                                                                  | `ssh` is no vendor, and a sketch draws two fields (phase 03, 2026-11-24)                                                                                                                                                          |
| [187]   | A Cloudflare zone and bucket belong to the one account their token reaches, read through `cloudflare_accounts` at planning, and a token that reaches several is refused with each listed                                                                                                                                                                                                                                                                   | The provider requires an account id, reads it from no variable, and a writer names no account (phase 03, 2026-11-24)                                                                                                              |
| [188]   | `backblaze.b2(bucket?)` and `cloudflare.r2(bucket?)` take a bucket by position, which `store` and `backup` require and `forms` refuses, and a bucket the engine makes is private with no other field                                                                                                                                                                                                                                                       | A form under `forms` derives a bucket per share, and a key's account fixes a B2 bucket's region (phase 03, 2026-11-24)                                                                                                            |
| [189]   | `github.repository({ visibility, merge })` imports the repository named by its `origin` and never creates it, `visibility` is GitHub's word, and `merge` names the one method allowed                                                                                                                                                                                                                                                                      | The repository exists before a first apply and holds the generated workflow, and GitHub's API names its merge methods so (phase 03, 2026-11-24)                                                                                   |
| [190]   | `tailscale.tailnet()` prints `"tailscale.tailnet"` and names the tailnet its credential owns, which the engine joins machines to and never creates                                                                                                                                                                                                                                                                                                         | No Tailscale resource creates a tailnet (phase 03, 2026-11-24)                                                                                                                                                                    |
| [191]   | `doppler.project(name)` takes by position the name of a project a person made before a first apply, as text Doppler accepts, which the engine reads and never creates                                                                                                                                                                                                                                                                                      | The secret store holds every credential before a first apply (phase 03, 2026-11-24)                                                                                                                                               |
| [192]   | A vendor's credential sits in the secret store under the variable names its provider reads, one or several, and the engine passes whichever complete set it finds                                                                                                                                                                                                                                                                                          | B2 reads two variables, and Tailscale and GitHub each read one of several sets (phase 03, 2026-11-24)                                                                                                                             |
| [193]   | The description gains a role for the forms that support an option with the first option a form lacks, and no option of these slices is one                                                                                                                                                                                                                                                                                                                 | A type enters with its consumer (phase 03, 2026-11-24)                                                                                                                                                                            |
| [194]   | Module `zirbana` gains `node`, `python`, `dotnet`, `rust`, `files`, `image`, `postgres`, `bucket`, `cache`, `stream`, `queue`, `setting`, and `secret`, each tagged by its own word                                                                                                                                                                                                                                                                        | The sketches draw each, and no source, request, or setting holds a mark (phase 03, 2026-11-24)                                                                                                                                    |
| [195]   | `env` of a source holds `"x-zirbana": { "key": "settings" }`, which types each value as a plain setting and has the `app` builder print the key its `settings` holds that value under                                                                                                                                                                                                                                                                      | Decision [127] needs the generator to know which field to search (phase 03, 2026-11-24)                                                                                                                                           |
| [196]   | A container's optional `port` means what a process row's means, a route to it and a `ready` probe naming no port use it, and a route to a container with no `port` is refused by name                                                                                                                                                                                                                                                                      | One word `port` means the port a thing listens on, for a process and a container alike (owner, on phase 03 research, 2026-11-24)                                                                                                  |
| [197]   | A vendor builder tags its value by module, a dot, and builder as one key (`{ "hetzner.server": {...} }`), or as that text where it holds no field, amending decision [101] for vendor modules alone                                                                                                                                                                                                                                                        | Vultr, Linode, and AWS each name their machine `instance`, and one key holding the module's name keeps them apart with each refused field at its path (owner, on phase 03 research, 2026-11-24)                                   |
| [198]   | The base whose build `files` serves is its second positional argument in every language, `files('dist', node('./apps/docs'))`, and the document still prints `from`                                                                                                                                                                                                                                                                                        | `from` is a keyword of Python, and no field needs a reserved word (owner, on phase 03 research, 2026-11-24)                                                                                                                       |
| [199]   | A list of at least one item is a sequence in Python, written `command=["exporter"]`, and the engine refuses an empty one at its field's path                                                                                                                                                                                                                                                                                                               | A Python writer writes a list as every other list of the sketches, and the engine's refusal keeps the path (owner, on phase 03 research, 2026-11-24)                                                                              |
| [200]   | The engine names its Docker API version on every request, and reports an older daemon's refusal with the command that installs the pinned release                                                                                                                                                                                                                                                                                                          | No field is dropped in silence, and the engine writes no version check of its own (owner, on phase 05 research, 2026-11-24)                                                                                                       |
| [201]   | The PostgreSQL image is built for both architectures and published by this repository at each release, and the catalog pins it by digest                                                                                                                                                                                                                                                                                                                   | A first `up` pulls one image, and a fixture runs the server a deployment runs (owner, on phase 06 research, 2026-11-24)                                                                                                           |
| [202]   | The docker driver reaches every daemon through `bollard`'s custom transport, a closure that opens a Unix stream here or a `russh` stream to a machine, speaks HTTP/1 through `hyper`, and puts `/v1.53` from `bollard::API_DEFAULT_VERSION` before each path until a `bollard` release does so itself                                                                                                                                                      | One transport serves step [04]'s SSH route already, and `deny.toml` refuses a Git dependency on `bollard`'s main branch (phase 05, 2026-11-24)                                                                                    |
| [203]   | The engine fetches Docker's install script at a pinned commit of `docker/docker-install` with its SHA-256 checked, runs it with `--version` at the pinned Engine release, and leaves Docker's package repository so a later system upgrade raises Docker                                                                                                                                                                                                   | A pin of the script alone installs whatever release the script names, and a hold keeps an old release, which newest-only refuses (phase 05, 2026-11-24)                                                                           |
| [204]   | A socket refused with `EACCES` while `/etc/group` lists the user in `docker` makes the engine run itself again under `sg docker -c` with its own arguments, once                                                                                                                                                                                                                                                                                           | Decision [124] serves the group through `sg` until the next login, and a process keeps the groups its login gave it (phase 05, 2026-11-24)                                                                                        |
| [205]   | The engine keeps its own files in `~/.zirbana` for user scope on a Mac and on Linux, and in `/var/lib/zirbana` for system scope on a machine                                                                                                                                                                                                                                                                                                               | Lima keeps `~/.lima` because a socket path holds 104 bytes on macOS, and the engine's Colima home and session socket sit inside this folder (phase 05, 2026-11-24)                                                                |
| [206]   | The engine runs `colima` as profile `zirbana` with `COLIMA_HOME` at `colima/` and `DOCKER_CONFIG` at `docker/` of its folder, both created before the first call, with `--activate=false`, and with its own `bin/` first on `PATH`                                                                                                                                                                                                                         | Colima takes `COLIMA_HOME` only where the folder exists and writes a Docker context even when it activates none (phase 05, 2026-11-24)                                                                                            |
| [207]   | The engine's guest takes every processor of the Mac, half its memory, Colima's 100 GiB disk, the `vz` type, and no mount, unless `docker` of `local` states `cpus` or `memory`                                                                                                                                                                                                                                                                             | Colima's 2 CPUs and 2 GiB link no Rust or .NET build, and no row of the model mounts a host folder (phase 05, 2026-11-24)                                                                                                         |
| [208]   | With no `start` in `docker` of `local`, the engine runs `colima start` on the first command of each boot that needs Docker, and nothing stops the guest but a restart of the Mac or a stated act                                                                                                                                                                                                                                                           | A guest stopped after each command would stop every stable container with it (phase 05, 2026-11-24)                                                                                                                               |
| [209]   | `start: 'login'` writes the launchd agent `zirbana.colima` in `gui/<uid>`, running `colima start --foreground --profile zirbana` with `RunAtLoad`, `KeepAlive` of `{ SuccessfulExit: false }`, `COLIMA_HOME`, `DOCKER_CONFIG`, and `PATH`, its output in `logs/colima.log`, and no `ProcessType`                                                                                                                                                           | `colima start -f` exits 0 when the guest already runs, which `{ SuccessfulExit: true }` would restart every 10 seconds, and `Background` throttles a guest that builds (phase 05, 2026-11-24)                                     |
| [210]   | A `cpus` or `memory` of `docker` that differs from what `colima status --json` reports is a planned restart of the guest, which `plan` names with every container of this computer it restarts                                                                                                                                                                                                                                                             | Colima ignores a size given to a running guest (phase 05, 2026-11-24)                                                                                                                                                             |
| [211]   | The engine writes nothing into a daemon's `daemon.json` and sets each container's log driver on the container itself, alike on its own guest, a Linux computer's daemon, and a machine                                                                                                                                                                                                                                                                     | A Linux computer's daemon settings belong to its owner, and one setting per container reads alike on every endpoint (phase 05, 2026-11-24)                                                                                        |
| [212]   | Docker objects carry labels under `zirbana.`: `project` (`<backend>.<environment>`, `sandbox`, `session`, or `probe`), `name` (the identity, `<kind>:<name>`), and on a container `config-hash`, `image`, `lifetime`, `deadline`, `renew`, `session`, and `engine` where each applies                                                                                                                                                                      | The prefix is the identity prefix of decision [35] of `BRIEF.md`, and a project value with no dot never equals a backend's (phase 05, 2026-11-24)                                                                                 |
| [213]   | A container of a row is named `zirbana.<backend>.<environment>.<name>` and joins the bridge network `zirbana.<backend>.<environment>` under its row name as alias, and a recreate follows Compose's order: create as `<id12>_<name>`, stop the old, remove it, rename the new                                                                                                                                                                              | One daemon holds one container per name, and two backends can each declare one name (phase 05, 2026-11-24)                                                                                                                        |
| [214]   | The config hash is SHA-256 over the RFC 8785 bytes of the `ContainerCreateBody` the driver sends, written by `serde_jcs`, with `labels`, `host_config.restart_policy`, and the resource fields of `ContainerUpdateBody` cleared, and with the image as its row writes it                                                                                                                                                                                   | The hash covers exactly what Docker receives in Docker's own field names, which Docker's API freezes, and the cleared fields are the ones Docker changes in place (phase 05, 2026-11-24)                                          |
| [215]   | The config hash is written as 64 lowercase hex digits by `hex::encode`                                                                                                                                                                                                                                                                                                                                                                                     | Compose writes SHA-256 in hex, and the output type of `sha2` 0.11 formats no hex (phase 05, 2026-11-24)                                                                                                                           |
| [216]   | A volume and a network carry `zirbana.project` and `zirbana.name` and no config hash, since the engine never recreates a volume and fixes a network's settings itself                                                                                                                                                                                                                                                                                      | Recreating a volume loses its data, and a network's config is its name and driver (phase 05, 2026-11-24)                                                                                                                          |
| [217]   | `zirbana.image` holds the digest of the reference as it was pulled, and the wanted digest is a pin's own digest or, for a reference by tag, the digest `inspect_registry_image` resolves at `plan`                                                                                                                                                                                                                                                         | A pin by digest needs no registry call, and a tag moves without its name changing (phase 05, 2026-11-24)                                                                                                                          |
| [218]   | `plan` compares a container's restart policy and resources with `inspect_container` and names an update in place, and names a recreate where the config-hash or image label differs                                                                                                                                                                                                                                                                        | Docker changes those two in place and fixes every other field at create (phase 05, 2026-11-24)                                                                                                                                    |
| [219]   | `apply` removes a container and a network of its project that no row wants, and `plan` lists each as a removal                                                                                                                                                                                                                                                                                                                                             | A merge that deletes a row is the stated act that ends a stable container, and delivery is one merge (phase 05, 2026-11-24)                                                                                                       |
| [220]   | `stop.within` reaches Docker rounded up to whole seconds                                                                                                                                                                                                                                                                                                                                                                                                   | Docker's stop timeout is a count of seconds (phase 05, 2026-11-24)                                                                                                                                                                |
| [221]   | `{ exec }` is a Docker `CMD` health check with `start_period` of `within`, `start_interval` of 1 second, `interval` of 30 seconds, `timeout` of 5 seconds, and 3 retries, and apply waits on `healthy` until `within` ends                                                                                                                                                                                                                                 | `CMD` runs in an image with no shell, and the start interval decides how soon a start is seen (phase 05, 2026-11-24)                                                                                                              |
| [222]   | A probe with no `within` waits 60 seconds                                                                                                                                                                                                                                                                                                                                                                                                                  | A start gate with no end hangs an apply, and 60 seconds is Testcontainers' limit (phase 05, 2026-11-24)                                                                                                                           |
| [223]   | A `{ http }` or `{ tcp }` probe is one helper from `curlimages/curl`, pinned by digest in `crates/drivers/src/docker/probe.pin`, run in the probed container's network namespace with `AutoRemove` and `zirbana.project=probe` and trying each second with a 1 second timeout until it passes, `within` ends, or the probed container exits, and `{ http }` passes on an answer below 400 with no redirect followed and `{ tcp }` on a connection accepted | curl tells a refused port (7) from an HTTP failure (22) and follows no redirect unless asked, which is the rule a daemon's probe can keep too (phase 05, 2026-11-24)                                                              |
| [224]   | A `{ http }` probe that names no port uses the `port` of its container or its app process, and on a row that states none, a daemon among them, it is refused at planning, naming the thing and the field                                                                                                                                                                                                                                                   | A daemon row holds no port, and an image's exposed port is known only after a pull, past planning (phase 05, 2026-11-24)                                                                                                          |
| [225]   | The engine probes a daemon of `local` itself at `127.0.0.1:<port>`, by a TCP connect for `{ tcp }` and an HTTP/1 `GET` through `hyper` for `{ http }`, under the rule of decision [223]                                                                                                                                                                                                                                                                    | A daemon runs on the host, outside Docker, where the engine runs too (phase 05, 2026-11-24)                                                                                                                                       |
| [226]   | An expiring container's first deadline is the label `zirbana.deadline` as an RFC 3339 instant in UTC, a renewed one is the file `deadlines/<container name>` of the engine's folder on its host, a JSON object of the deadline and the received bytes of the last sweep written by rename, and a recreate carries the deadline then in force as its new label                                                                                              | A label is fixed at create, and a recreate for a changed config must not extend a lifetime (phase 05, 2026-11-24)                                                                                                                 |
| [227]   | A renewal moves a deadline to the later of itself and now plus the stated time, and is written only when that moves it by 5% of that time                                                                                                                                                                                                                                                                                                                  | It is Coder's rule as Coder's source states it, and it keeps writes few (phase 05, 2026-11-24)                                                                                                                                    |
| [228]   | Traffic renews an expiring container when the bytes it received over its networks, summed from a one-shot `stats`, differ between two sweeps                                                                                                                                                                                                                                                                                                               | A container that polls out would renew itself on sent bytes (phase 05, 2026-11-24)                                                                                                                                                |
| [229]   | `plan`, `tend`, and the session process read Docker by list with label filters and watch no event stream                                                                                                                                                                                                                                                                                                                                                   | The engine is no resident watcher, and each reader runs at a moment of its own (phase 05, 2026-11-24)                                                                                                                             |
| [230]   | The supervisor driver writes a property list as XML through `quick-xml`'s writer from a typed job record, with the XML declaration, Apple's PLIST 1.0 doctype, and tab indentation                                                                                                                                                                                                                                                                         | `plist` requires `time`, which the bans refuse, and `quick-xml`, which `plist` writes through, needs `memchr` alone (phase 05, 2026-11-24)                                                                                        |
| [231]   | A user-scope job takes `gui/<uid>` when the user owns `/dev/console` and `user/<uid>` otherwise, and a system-scope job `system`                                                                                                                                                                                                                                                                                                                           | A user who reaches the Mac over SSH has no login session for `gui/<uid>`, and Homebrew reaches the same rule through its SSH and console checks (phase 05, 2026-11-24)                                                            |
| [232]   | Every daemon states `PATH` as `/usr/bin:/bin:/usr/sbin:/sbin` on a Mac and `/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin` on Linux, and its `command` is resolved to an absolute path at planning                                                                                                                                                                                                                                                     | Each is its supervisor's own search path, and the product assumes no package manager of a consumer (phase 05, 2026-11-24)                                                                                                         |
| [233]   | Status is `launchctl list <label>`: exit 113 means not loaded, `"PID" = n;` running, and `"LastExitStatus" = n;` a raw wait status with exit code `n >> 8` and signal `n & 0x7f`                                                                                                                                                                                                                                                                           | `print` is no interface, and `list` prints those keys in a stable dictionary (phase 05, 2026-11-24)                                                                                                                               |
| [234]   | An update runs `bootout` again while it exits 36, takes 3 and 113 as already gone, then runs `enable` and `bootstrap`                                                                                                                                                                                                                                                                                                                                      | A job leaves its domain after `bootout` returns, and Homebrew's loop is the one a long-lived peer runs (phase 05, 2026-11-24)                                                                                                     |
| [235]   | A daemon carries no hash of its spec: the engine reloads every file it writes in the same step, compares bytes on disk with the wanted file, and reads presence by status, and systemd's `NeedDaemonReload` names a unit loaded from older bytes                                                                                                                                                                                                           | A loaded job differs from its file only by a person's hand, which the byte comparison sees, and `launchctl list` prints no environment (phase 05, 2026-11-24)                                                                     |
| [236]   | A daemon's standard output and error both go to `logs/<identity>.log` of the engine's folder, and `tend` rotates a file past `logs.max` by copying it to `.1` and truncating it in place, keeping four rotated files                                                                                                                                                                                                                                       | launchd and systemd open the file before exec and never reopen it, so a rename would leave the daemon writing to the old file (phase 05, 2026-11-24)                                                                              |
| [237]   | `limits.files` writes `NumberOfFiles` in both soft and hard limits on launchd and `LimitNOFILE=` on systemd, `limits.cpus` writes `CPUQuota=` of 100% per processor, and `limits.memory` writes `MemoryMax=`                                                                                                                                                                                                                                               | A soft limit above its hard one fails, and `CPUQuota=` counts one processor as 100% (phase 05, 2026-11-24)                                                                                                                        |
| [238]   | A unit whose `ready` is not `'notify'` is `Type=exec`                                                                                                                                                                                                                                                                                                                                                                                                      | `exec` fails `systemctl start` when the binary cannot run, and systemd's page recommends it (phase 05, 2026-11-24)                                                                                                                |
| [239]   | A daemon's `secrets` reach it as variables in a file of mode 0600, `EnvironmentVariables` on launchd and `EnvironmentFile=` on systemd, and systemd's `LoadCredential=` is not used                                                                                                                                                                                                                                                                        | launchd has no credential store, so one model serves both supervisors, and launchctl's rule of no group or world write permits mode 0600 (phase 05, 2026-11-24)                                                                   |
| [240]   | Removal lists supervisor files by the prefix of their backend and environment, `zirbana.<backend>.<environment>.`, and never by `zirbana.` alone                                                                                                                                                                                                                                                                                                           | The engine's own jobs `zirbana.colima` and `zirbana.tend` share the shorter prefix (phase 05, 2026-11-24)                                                                                                                         |
| [241]   | `binary: file(...)` is copied to `daemons/<identity>/` of the engine's folder at mode 0755, and the own copy sits at `engine/<version>/zirbana`, which `tend` removes once no job names it                                                                                                                                                                                                                                                                 | A unit cannot point into a project's packages, and a release leaves its old copy behind (phase 05, 2026-11-24)                                                                                                                    |
| [242]   | The session process listens on `session/<engine version>.sock` of the engine's folder, keyed by `CARGO_PKG_VERSION`, and speaks JSON-RPC 2.0 one message per line, typed by `jsonrpsee-types` and framed by `tokio-util`'s `LinesCodec` with a limit of 1 MiB                                                                                                                                                                                              | Two releases speak two protocols, the ledger names that pair, and a line codec is the form rmcp and the stdio adapter of `ARCHITECTURE.md` section 03 already speak (phase 05, 2026-11-24)                                        |
| [243]   | Only the engine connects to the session process: a declaring package starts `zirbana session attach` as a child and speaks the same JSON lines over its stdio, and that child holds the socket connection for the test process                                                                                                                                                                                                                             | The socket path, the start of the process, and its key are written once, in the engine, and a killed test process group takes the child with it, which closes the connection (phase 05, 2026-11-24)                               |
| [244]   | The engine starts the session process by running its own binary again as `zirbana session serve` with null standard streams, and that process calls `rustix::process::setsid` before anything else                                                                                                                                                                                                                                                         | `rustix`'s `setsid` is a safe function, so no `unsafe` code and no unstable feature is needed, and null streams keep a caller's pipe from waiting on it (phase 05, 2026-11-24)                                                    |
| [245]   | `serve` takes an exclusive `flock` on `session/<engine version>.lock`, removes a stale socket file, and binds, a second `serve` that fails the lock exits, and `attach` retries its connect for 5 seconds after it starts `serve`                                                                                                                                                                                                                          | Two test processes start at once, and a killed process leaves its socket file behind, since dropping a listener unlinks nothing (phase 05, 2026-11-24)                                                                            |
| [246]   | A session label is the SHA-256 in hex of the test runner's process id and start time, the runner being the parent of the process that starts `attach`, read with `sysinfo`, and `up` labels its own process the same way                                                                                                                                                                                                                                   | The test processes of one run share one parent, so one server serves the run, and a start time keeps a reused process id from joining an old session (phase 05, 2026-11-24)                                                       |
| [247]   | The session process removes a label's objects 10 seconds after that label's last connection closes, and exits 60 seconds after it holds no label and runs no removal                                                                                                                                                                                                                                                                                       | They are Ryuk's two waits, so a test runner that restarts a worker between files keeps its server (phase 05, 2026-11-24)                                                                                                          |
| [248]   | The session process creates nothing and removes by label alone, containers by force with their anonymous volumes, then networks, then volumes of the label, each tried up to 10 times, and `attach` creates each object with `zirbana.session` and `zirbana.engine`                                                                                                                                                                                        | Ryuk counts and removes and no more, and a caller that holds its connection before it creates leaves no object outside a count (phase 05, 2026-11-24)                                                                             |
| [249]   | The session process checks no peer credential                                                                                                                                                                                                                                                                                                                                                                                                              | Its socket sits in the user's own folder, and the owner's rule takes no handshake gate into code (phase 05, 2026-11-24)                                                                                                           |
| [250]   | `tend` runs every 15 minutes, as `OnCalendar=*:0/15` with `Persistent=true` and as `StartCalendarInterval` at minutes 0, 15, 30, and 45                                                                                                                                                                                                                                                                                                                    | An hourly sweep lets a one-hour lifetime run for two (phase 05, 2026-11-24)                                                                                                                                                       |
| [251]   | `tend` is a user agent in `gui/<uid>` on a Mac, a user timer with lingering enabled on a Linux developer computer, and a system timer in the baseline of a machine                                                                                                                                                                                                                                                                                         | A user timer runs only while its user's manager runs, and systemd's polkit default lets a user enable its own lingering with no sudo (phase 05, 2026-11-24)                                                                       |
| [252]   | A sweep removes each container past its deadline, each object labelled `zirbana.session` whose engine's session socket does not answer, each probe helper left behind, and each own copy no job names, and rotates daemon logs                                                                                                                                                                                                                             | An object's `zirbana.engine` names the one socket that owns it, so no label of a creator process is needed (phase 05, 2026-11-24)                                                                                                 |
| [253]   | A host process reads a part's `HOST` as `127.0.0.1`                                                                                                                                                                                                                                                                                                                                                                                                        | Colima forwards IPv4 alone, and Node resolves `localhost` to `::1` first (phase 05, 2026-11-24)                                                                                                                                   |
| [254]   | A host process reaches a part through a port published on `127.0.0.1` at a port Docker picks, kept across `up` runs as a label on the part's kept volume                                                                                                                                                                                                                                                                                                   | A fixed port collides across backends, and a developer's saved client keeps working when the port stays (phase 05, 2026-11-24)                                                                                                    |
| [255]   | Two processes of `local` that state one `port` are refused at planning, naming both                                                                                                                                                                                                                                                                                                                                                                        | `exec` runs each on this computer, where one port holds one listener (phase 05, 2026-11-24)                                                                                                                                       |
| [256]   | The engine adds `host.docker.internal:host-gateway` to every container of `local` on Linux, as Colima provides it on a Mac, and an app run by `exec` that a container reaches binds `0.0.0.0`                                                                                                                                                                                                                                                              | A Linux host reaches a loopback bind from no container, and Colima's alias reaches even a loopback bind (phase 05, 2026-11-24)                                                                                                    |
| [257]   | A sandbox with `on` returns connection values that `zirbana connect` reaches through an SSH forward it holds while it runs                                                                                                                                                                                                                                                                                                                                 | A machine's loopback is closed to a caller on another computer, and a part is never exposed on a public address (phase 05, 2026-11-24)                                                                                            |
| [258]   | A part reached from another machine is published on its machine's private network address alone                                                                                                                                                                                                                                                                                                                                                            | A port on `0.0.0.0` bypasses ufw, and parts are never exposed on a public address (phase 05, 2026-11-24)                                                                                                                          |

## [17]-[SOURCES]

### [17.1]-[PAGES]

Pages read on 2026-11-12, each with its repository tag or commit where one exists and how much was read. Rows [54], [55], and [60] to [110] were read on 2026-11-14:

| [INDEX] | [SOURCE]                                                                            | [VERSION]                           | [READ]     |
| :-----: | :---------------------------------------------------------------------------------- | :---------------------------------- | :--------- |
|  [01]   | Radius concepts: types, recipes, environments                                       | Docs `86b1e7bd49`, `v0.62.0`        | Full       |
|  [02]   | Score overview and Compose provisioners                                             | Docs `c46073eedd`, `0.49.0`         | Full       |
|  [03]   | Crossplane introduction and compositions                                            | `v2.4`                              | Partial    |
|  [04]   | Humanitec resource definitions                                                      | Read date                           | Excerpt    |
|  [05]   | Aspire documentation text file                                                      | `v13.6.5`                           | Partial    |
|  [06]   | Encore infrastructure config, testing, posts                                        | `v1.58.8`                           | Partial    |
|  [07]   | SST linking and components                                                          | `v4.17.2`                           | Excerpt    |
|  [08]   | NixOS manual, PostgreSQL chapter                                                    | Branch `release-26.05`              | Partial    |
|  [09]   | Readme of `comin`                                                                   | `v0.14.0`                           | Full       |
|  [10]   | README of `nixos-anywhere`                                                          | `1.13.0`                            | Partial    |
|  [11]   | CloudNativePG image volume extensions                                               | `v1.30.1`                           | Partial    |
|  [12]   | Pigsty README                                                                       | `v4.5.0`                            | Partial    |
|  [13]   | Dagger services page and API reference                                              | `v0.21.11`                          | Full       |
|  [14]   | Coder workspace lifecycle and schedules                                             | `v2.39.4`                           | Excerpt    |
|  [15]   | Incus instance types, creation, properties                                          | `v7.6.0`                            | Full       |
|  [16]   | Kamal accessories                                                                   | `v2.12.0`                           | Partial    |
|  [17]   | Uncloud README                                                                      | `v0.22.0`                           | Partial    |
|  [18]   | Dokploy architecture and databases                                                  | `v0.31.1`                           | Excerpt    |
|  [19]   | Testcontainers for Node.js documentation                                            | `v12.2.1`                           | Partial    |
|  [20]   | Pulumi time-to-live stacks and drift                                                | Read date                           | Partial    |
|  [21]   | Twelve-Factor App, backing services                                                 | 2017                                | Full       |
|  [22]   | CNCF Platforms White Paper                                                          | Read date                           | Partial    |
|  [23]   | OpenGitOps principles                                                               | `v1.0.0`                            | Full       |
|  [24]   | PostgreSQL versioning policy                                                        | Read date                           | Partial    |
|  [25]   | GitHub Docker service containers                                                    | Read date                           | Partial    |
|  [26]   | PGlite introduction                                                                 | Read date                           | Full       |
|  [27]   | Why DuckDB                                                                          | Read date                           | Partial    |
|  [28]   | Wing Cloud closure                                                                  | 2025-04-09                          | Excerpt    |
|  [29]   | Klotho releases                                                                     | `v0.7.2`, 2024-08-21                | Full       |
|  [30]   | Docker Hub tags of `postgres`                                                       | `19`, read 2026-11-24               | Partial    |
|  [31]   | Home page of nginx                                                                  | Read date                           | Partial    |
|  [32]   | Garage README and tags                                                              | Tag `v2.5.0`                        | Full       |
|  [33]   | RustFS README                                                                       | `1.0.5`                             | Partial    |
|  [34]   | SeaweedFS README                                                                    | `4.53`                              | Excerpt    |
|  [35]   | MinIO README and repository state                                                   | Archived, 2025-10-16                | Partial    |
|  [36]   | Colima README                                                                       | `v0.10.3`                           | Partial    |
|  [37]   | Kubernetes overview                                                                 | Read date, `v1.37.2`                | Partial    |
|  [38]   | K3s documentation home                                                              | Read date, `v1.37.2+k3s1`           | Full       |
|  [39]   | Twelve-Factor App, concurrency                                                      | 2017                                | Full       |
|  [40]   | Docker Engine overview and Docker contexts                                          | Read date                           | Partial    |
|  [41]   | Valkey README                                                                       | `9.1.3`                             | Partial    |
|  [42]   | Apple, Creating Launch Daemons and Agents                                           | Archive page, read date             | Partial    |
|  [43]   | Manual page `systemd.service`                                                       | systemd 262                         | Partial    |
|  [44]   | Docker, Start containers automatically                                              | Read date                           | Partial    |
|  [45]   | Kubernetes workloads                                                                | Read date, `v1.37.2`                | Partial    |
|  [46]   | NGINX native ACME announcement                                                      | 2025-08                             | Excerpt    |
|  [47]   | Module `ngx_http_auth_request_module`                                               | Read date                           | Excerpt    |
|  [48]   | NGINX Gateway Fabric documentation and README                                       | `2.8`                               | Excerpt    |
|  [49]   | Traefik Kubernetes Gateway API provider                                             | `v3.8`                              | Excerpt    |
|  [50]   | Souin Traefik middleware, plugin page, and README                                   | Read date                           | Excerpt    |
|  [51]   | Traefik Enterprise HTTP cache middleware                                            | Read date                           | Excerpt    |
|  [52]   | Traefik forum, static files behind Traefik                                          | Read date                           | Excerpt    |
|  [53]   | Rasm `infra/platform-stack.ts`                                                      | Commit `18b19d2df`                  | Full       |
|  [54]   | Manual page `launchd.plist`                                                         | macOS 27.0.1                        | Files      |
|  [55]   | Manual page `launchctl`                                                             | macOS 27.0.1                        | Files      |
|  [56]   | Docker reference of `docker container run`                                          | Read date                           | Unrecorded |
|  [57]   | Docker object labels                                                                | Read date                           | Unrecorded |
|  [58]   | Docker reference of `docker container update`                                       | Read date                           | Unrecorded |
|  [59]   | Manual pages `systemd.unit`, `loginctl`, `sd_notify`                                | Read date                           | Unrecorded |
|  [60]   | Alchemy packages `hetzner` and `State`                                              | `2.0.0-beta.87`, commit `b50f3f51`  | Files      |
|  [61]   | Dokku K3s scheduler documentation                                                   | Branch `master`                     | Files      |
|  [62]   | Kamal: app boot, registry, Docker install, health                                   | Commit `e3ec7b6`, after `v2.12.0`   | Files      |
|  [63]   | kamal-proxy router and README                                                       | Commit `01ec8b8`                    | Partial    |
|  [64]   | Uncloud deploy strategy and install script                                          | `v0.22.0`                           | Files      |
|  [65]   | Coolify and Dokploy server setup                                                    | `v4.7.5`, `v0.31.2`                 | Files      |
|  [66]   | Docker Compose reconciliation, config hash, labels                                  | `5.8.0`                             | Files      |
|  [67]   | Testcontainers Ryuk, Node reaper, Rust watchdog                                     | Ryuk `0.14.0`                       | Files      |
|  [68]   | Aspire source: PostgreSQL hosting, connection properties, orchestrator host         | Commit `3ed1c75`                    | Files      |
|  [69]   | Encore test databases and runtime configuration                                     | Commit `8a7465a`                    | Files      |
|  [70]   | `pg-schema-diff` README, tests, plan source                                         | `1.0.9`                             | Files      |
|  [71]   | `pgschema` README, release assets, and workflows                                    | `1.15.0`                            | Files      |
|  [72]   | pgautoupgrade entrypoint and Dockerfile                                             | Read date                           | Files      |
|  [73]   | CloudNativePG upgrades, backup, storage                                             | `v1.30.1`                           | Files      |
|  [74]   | Pigsty PostgreSQL defaults and tuning templates                                     | `4.6.0`                             | Files      |
|  [75]   | Traefik Kubernetes advanced page and releases                                       | `v3.7.19`, `v3.8` at `rc.3`         | Files      |
|  [76]   | `nginx-acme` README and the official image's Dockerfile                             | `0.4.2`                             | Files      |
|  [77]   | Garage S3 compatibility                                                             | Read date                           | Full       |
|  [78]   | K3s requirements, registry mirror, networking services                              | `v1.37.2+k3s1`                      | Files      |
|  [79]   | Kubernetes website: Deployment, pod lifecycle, assigning pods to nodes              | Branch `main`                       | Files      |
|  [80]   | score-k8s default provisioners                                                      | Branch `main`                       | Files      |
|  [81]   | Homebrew services, and `kardianos/service`                                          | Branch `master`                     | Files      |
|  [82]   | Lima autostart                                                                      | `2.3.0`                             | Files      |
|  [83]   | Colima start command and Docker runtime                                             | `0.10.3`, commit `00f6c29`          | Files      |
|  [84]   | systemd manual sources: unit, exec, timer                                           | `262.2`                             | Files      |
|  [85]   | Docker documentation source: start containers automatically, `local` log driver     | Branch `main`                       | Files      |
|  [86]   | Coder activity bump and reporter                                                    | `2.39.4`                            | Files      |
|  [87]   | Modal sandboxes and E2B sandbox pages                                               | Read date                           | Partial    |
|  [88]   | pgmq README and workflows                                                           | `v1.13.2`                           | Files      |
|  [89]   | Graphile Worker cron, pg-boss timekeeper, BullMQ job scheduler, River periodic jobs | Branch heads                        | Files      |
|  [90]   | BullMQ, going to production                                                         | Read date                           | Partial    |
|  [91]   | Temporal `sdk-rust`: C bridge and activity task messages                            | Commit `c451292`                    | Files      |
|  [92]   | SST run, state provider, and Python SDK                                             | Commit `6bb81a1`                    | Files      |
|  [93]   | OpenTofu state encryption                                                           | `v1.13.9`                           | Files      |
|  [94]   | uv Docker guide                                                                     | Read date                           | Unrecorded |
|  [95]   | Railpack, Cloud Native Buildpacks, and Paketo documentation                         | Read date                           | Unrecorded |
|  [96]   | PostgreSQL 19 release notes                                                         | Dated 2026-10-09                    | Partial    |
|  [97]   | PostgreSQL 19 RC 2 announcement and roadmap                                         | 2026-11-12                          | Partial    |
|  [98]   | PGDG apt repository, `trixie-pgdg`                                                  | Read date                           | Partial    |
|  [99]   | pgBackRest releases                                                                 | `2.60.1`, with `2.59.2` for 19beta4 | Partial    |
| [100]   | PgBouncer release and CI workflow                                                   | `1.26.1`                            | Files      |
| [101]   | gitoxide, GitButler's snapshot, Cargo's file listing, libgit2 filters, `ignore`     | `gix` 0.90.0, `git2` 0.21.0         | Files      |
| [102]   | Jujutsu working copy and configuration                                              | `0.47.1`                            | Partial    |
| [103]   | pnpm filtering, uv metadata, `cargo metadata`, MSBuild evaluation, Turborepo        | pnpm 12.21, uv 0.13.8               | Partial    |
| [104]   | BuildKit content hash and Dockerfile frontend, `bollard` build and file sync        | BuildKit 0.35.0, `bollard` 0.21.1   | Files      |
| [105]   | Kamal build command and pull request 1409                                           | Branch `main`                       | Files      |
| [106]   | Nix Git fetcher and issue 7107                                                      | Branch `master`                     | Files      |
| [107]   | werf giterminism, GoReleaser's dirty-state page, and pnpm issue 6646                | Branch heads                        | Files      |
| [108]   | Skaffold issue 7822 and buildx Git metadata                                         | Branch heads                        | Files      |
| [109]   | BuildKit Git source and file sync, Git protocol version 2, Docker's package         | BuildKit 0.35.0, Git 2.56.1         | Files      |
| [110]   | pnpm deploy, uv build backend, `dotnet publish` items                               | pnpm 12.20, uv 0.13.7               | Unrecorded |

Partial marks a page read from its start through every passage cited, Excerpt marks search passages alone, Files marks named source files read from a clone or a raw fetch at the stated version, and Unrecorded marks a page whose reader stated no extent. `research/builder-review.md` holds what rows [60] to [95] state, `research/postgres-19.md` what rows [96] to [100] state, and `research/build-input.md` what rows [101] to [110] state, each with what its reader could not confirm.

Not read: PM2 and s6 for section 08, Nitric and tsdevstack, what Humanitec runs on and how it is licensed, and which Pulumi plans include drift schedules and time-to-live stacks beyond those its pages name.

### [17.2]-[ADDRESSES]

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
- [50]: https://github.com/darkweak/souin/blob/master/README.md
- [51]: https://doc.traefik.io/traefik-enterprise/middlewares/http-cache/
- [52]: https://community.traefik.io/t/is-it-always-necessary-to-use-another-webserver-to-deliver-static-files-or-is-traefik-v2-also-able-to-do-that/5287
- [53]: https://github.com/bsamiee/Rasm/blob/18b19d2df/infra/platform-stack.ts
- [54]: https://keith.github.io/xcode-man-pages/launchd.plist.5.html
- [55]: https://keith.github.io/xcode-man-pages/launchctl.1.html
- [56]: https://docs.docker.com/reference/cli/docker/container/run/
- [57]: https://docs.docker.com/engine/manage-resources/labels/
- [58]: https://docs.docker.com/reference/cli/docker/container/update/
- [59]: no address recorded, pages named by title alone
- [60]: https://github.com/alchemy-run/alchemy/tree/main/packages/hetzner/src and https://github.com/alchemy-run/alchemy/tree/main/packages/alchemy/src/State
- [61]: https://github.com/dokku/dokku/blob/master/docs/deployment/schedulers/k3s.md
- [62]: https://github.com/basecamp/kamal/blob/main/lib/kamal/commands/docker.rb, with `lib/kamal/cli/app/boot.rb`, `lib/kamal/commands/registry.rb`, and `lib/kamal/cli/build/port_forwarding.rb` of that repository
- [63]: https://github.com/basecamp/kamal-proxy/blob/main/internal/server/router.go
- [64]: https://github.com/psviderski/uncloud/blob/main/scripts/install.sh, with `pkg/client/deploy/strategy.go` of that repository
- [65]: no address recorded, files named by path: Coolify `app/Actions/Server/InstallDocker.php` and `app/Jobs/ApplicationDeploymentJob.php`, Dokploy `packages/server/src/setup/server-setup.ts`
- [66]: https://github.com/docker/compose/blob/main/pkg/compose/reconcile.go and https://github.com/docker/compose/blob/main/internal/confighash/hash.go
- [66]: https://github.com/docker/compose/blob/main/pkg/compose/observed_state.go and https://github.com/docker/compose/blob/main/pkg/api/labels.go
- [67]: https://github.com/testcontainers/moby-ryuk/blob/main/reaper.go and https://github.com/testcontainers/testcontainers-node/blob/main/packages/testcontainers/src/reaper/reaper.ts
- [67]: https://github.com/testcontainers/testcontainers-rs/blob/main/testcontainers/src/watchdog.rs
- [68]: https://github.com/microsoft/aspire/blob/main/src/Aspire.Hosting.PostgreSQL/PostgresBuilderExtensions.cs and https://github.com/microsoft/aspire/blob/main/docs/specs/connection-properties.md
- [68]: https://github.com/microsoft/aspire/blob/main/src/Aspire.Hosting/Dcp/DcpHost.cs and https://github.com/microsoft/aspire/blob/main/src/Aspire.Hosting.Azure.PostgreSQL/AzurePostgresExtensions.cs
- [69]: https://github.com/encoredev/encore/blob/main/cli/daemon/sqldb/db.go and https://github.com/encoredev/encore/blob/main/runtimes/core/src/infracfg.rs
- [70]: https://github.com/stripe/pg-schema-diff/blob/main/README.md and https://github.com/stripe/pg-schema-diff/blob/main/.github/workflows/run-tests.yaml
- [71]: https://github.com/pgplex/pgschema/blob/main/README.md and https://github.com/pgplex/pgschema/blob/main/.github/workflows/release.yml
- [72]: https://github.com/pgautoupgrade/docker-pgautoupgrade
- [73]: https://github.com/cloudnative-pg/cloudnative-pg/blob/main/docs/src/postgres_upgrades.md and https://github.com/cloudnative-pg/cloudnative-pg/blob/main/docs/src/backup.md
- [74]: https://github.com/pgsty/pigsty/blob/main/roles/pgsql/defaults/main.yml and https://github.com/pgsty/pigsty/blob/main/roles/pgsql/templates/oltp.yml
- [75]: https://github.com/traefik/traefik/blob/master/docs/content/expose/kubernetes/advanced.md and https://github.com/traefik/traefik/releases
- [76]: https://github.com/nginx/nginx-acme/blob/main/README.md and https://github.com/nginxinc/docker-nginx/blob/master/mainline/debian/Dockerfile
- [77]: https://garagehq.deuxfleurs.fr/documentation/reference-manual/s3-compatibility/
- [78]: https://docs.k3s.io/, pages `installation/requirements.md`, `registry-mirror.md`, and `networking-services.md` of its source
- [79]: https://github.com/kubernetes/website/blob/main/content/en/docs/concepts/workloads/controllers/deployment.md, with `pod-lifecycle.md` and `assign-pod-node.md` of that repository
- [80]: https://github.com/score-spec/score-k8s/blob/main/internal/provisioners/default/zz-default.provisioners.yaml
- [81]: https://github.com/Homebrew/brew/blob/master/Library/Homebrew/service.rb and https://github.com/kardianos/service/blob/master/service_darwin.go
- [82]: https://github.com/lima-vm/lima/tree/master/pkg/autostart
- [83]: https://github.com/abiosoft/colima/blob/main/cmd/start.go, with `environment/container/docker/docker.go` of that repository
- [84]: https://github.com/systemd/systemd/blob/main/man/systemd.unit.xml, with `systemd.exec.xml` and `systemd.timer.xml` of that folder
- [85]: https://github.com/docker/docs/blob/main/content/manuals/engine/containers/start-containers-automatically.md, with `content/manuals/engine/logging/drivers/local.md` of that repository
- [86]: https://github.com/coder/coder/blob/main/coderd/workspacestats/activitybump.go
- [87]: https://modal.com/docs/guide/sandboxes and https://docs.e2b.dev/sandbox
- [88]: https://github.com/pgmq/pgmq
- [89]: https://github.com/graphile/worker/blob/main/src/cron.ts and https://github.com/timgit/pg-boss/blob/master/src/timekeeper.ts
- [89]: https://github.com/taskforcesh/bullmq/blob/HEAD/src/commands/updateJobScheduler-12.lua and https://github.com/riverqueue/river/blob/HEAD/periodic_job.go
- [90]: https://docs.bullmq.io/guide/going-to-production
- [91]: https://github.com/temporalio/sdk-rust/blob/HEAD/crates/sdk-core-c-bridge/src/worker.rs
- [92]: https://github.com/anomalyco/sst/blob/dev/pkg/project/run.go and https://github.com/anomalyco/sst/blob/dev/sdk/python/src/sst/__init__.py
- [93]: https://github.com/opentofu/opentofu/blob/v1.13.9/website/docs/language/state/encryption.mdx
- [94]: no address recorded, page named by title alone
- [95]: no address recorded, pages named by title alone
- [96]: https://www.postgresql.org/docs/19/release-19.html
- [97]: https://www.postgresql.org/about/news/postgresql-187-1712-1616-1520-1425-and-19-rc-2-released-3442/ and https://www.postgresql.org/developer/roadmap/
- [98]: https://apt.postgresql.org/pub/repos/apt/dists/trixie-pgdg/Release
- [99]: https://github.com/pgbackrest/pgbackrest/releases/tag/release/2.59.2
- [100]: https://github.com/pgbouncer/pgbouncer/blob/master/.github/workflows/pgbouncer-ci.yml
- [101]: https://github.com/GitoxideLabs/gitoxide/blob/main/gix/src/filter.rs and https://github.com/gitbutlerapp/gitbutler/blob/master/crates/but-core/src/repo_ext.rs
- [101]: https://github.com/rust-lang/cargo/blob/master/src/sources/path.rs and https://github.com/libgit2/libgit2/blob/main/src/libgit2/filter.c
- [101]: https://github.com/BurntSushi/ripgrep/blob/master/crates/ignore/src/walk.rs
- [102]: https://jj-vcs.github.io/jj/latest/working-copy/ and https://jj-vcs.github.io/jj/latest/config/
- [103]: https://pnpm.io/filtering and https://github.com/astral-sh/uv/blob/main/docs/reference/internals/metadata.md
- [103]: https://doc.rust-lang.org/cargo/commands/cargo-metadata.html and https://learn.microsoft.com/en-us/visualstudio/msbuild/evaluate-items-and-properties
- [103]: https://github.com/vercel/turborepo/blob/main/crates/turborepo-repository/src/cargo.rs
- [104]: https://github.com/moby/buildkit/blob/master/cache/contenthash/tarsum.go and https://github.com/moby/buildkit/blob/master/frontend/dockerfile/dockerfile2llb/convert.go
- [104]: https://github.com/fussybeaver/bollard/blob/v0.21.1/src/image.rs and https://github.com/fussybeaver/bollard/pull/802
- [105]: https://github.com/basecamp/kamal/blob/main/lib/kamal/cli/build.rb and https://github.com/basecamp/kamal/pull/1409
- [106]: https://github.com/NixOS/nix/blob/master/src/libfetchers/git.cc and https://github.com/NixOS/nix/issues/7107
- [107]: https://github.com/werf/werf/blob/main/docs/pages_en/usage/project_configuration/giterminism.md and https://goreleaser.com/errors/dirty
- [107]: https://github.com/pnpm/pnpm/issues/6646
- [108]: https://github.com/GoogleContainerTools/skaffold/issues/7822 and https://github.com/docker/buildx/blob/master/build/git.go
- [109]: https://github.com/moby/buildkit/blob/v0.35.0/source/git/source.go and https://github.com/moby/buildkit/issues/7241
- [109]: https://github.com/moby/buildkit/blob/v0.35.0/source/local/source.go and https://github.com/git/git/blob/v2.56.1/Documentation/gitprotocol-v2.adoc
- [109]: https://github.com/docker/docker-ce-packaging/blob/main/deb/common/control
- [110]: https://pnpm.io/cli/deploy and https://docs.astral.sh/uv/concepts/build-backend/
- [110]: https://learn.microsoft.com/en-us/visualstudio/msbuild/evaluate-items-and-properties
