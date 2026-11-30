# [MODEL]

What each part of the product is called, which kinds a consumer declares, the levels a backend divides into, and the one graph every change of the engine runs through.

## [01]-[VERDICT]

Every part of the product runs in production somewhere, and no system joins all parts:
- Requests separated from forms chosen per environment exist in Radius, Score, Crossplane, and Humanitec
- App models written in a general-purpose language exist in Aspire, Encore, and SST
- Machines declared whole in code exist in NixOS, with unattended install and deployment by Git push
- Machines, containers, secrets, and a code host declared in one language with plan and drift exist in Alchemy
- PostgreSQL with extensions, pooling, and backup preset exists in Pigsty and CloudNativePG
- One definition feeding development, test, and deployment exists in Aspire and Encore
- Reconciliation without typed commands exists in comin, Crossplane, and Pulumi Deployments
- Values of one module accepted by a field of another, with no glue module, exist in Dagger
- One app model on plain machines and on K3s exists in Dokku

Limits of each system decide what remains to build:
- Radius, Crossplane, and CloudNativePG run on Kubernetes and declare in YAML, and Score declares in YAML and applies nothing
- Aspire and Encore model app and resources, and neither declares a rented machine or repository settings
- NixOS covers machine and services in Nix, and hosted vendors and repository settings sit outside it
- Pigsty covers PostgreSQL on Linux through Ansible inventory files
- Alchemy serves TypeScript alone and drives each vendor API through its own generated client

No system holds vendor resources, machines, a catalog with a self-hosted and a hosted form per member, apps built into images, sandboxes, and fixtures, on rented or owned Linux machines, with a cluster or without one, in every language a consumer writes.

## [02]-[TERMS]

### [02.1]-[FIELD_TERMS]

Words for each part, with the field term each stands for:

| [INDEX] | [PLAIN_WORD]                | [FIELD_TERM]          | [MEANING]                                                                 |
| :-----: | :-------------------------- | :-------------------- | :------------------------------------------------------------------------ |
|  [01]   | Host, VPS                   | Machine               | Linux system with an address, rented or owned                             |
|  [02]   | Container for a tool        | Application container | One prebuilt program per container                                        |
|  [03]   | Container as a whole system | System container      | Full Linux distribution sharing a kernel with its machine                 |
|  [04]   | Database and its kind       | Backing service       | Service an app consumes over a network                                    |
|  [05]   | Kind of thing               | Resource type         | Interface a request names, with inputs and connection outputs             |
|  [06]   | Self-hosted or hosted       | Implementation        | How one resource type is made in one place                                |
|  [07]   | Who supplies it             | Capability provider   | Vendor or own machine behind an implementation                            |
|  [08]   | Whole set of ready things   | Catalog               | Resource types with their implementations                                 |
|  [09]   | App                         | Workload              | Built program with its resource requests                                  |
|  [10]   | Where it runs               | Compute environment   | Machine group or cluster that runs workloads                              |
|  [11]   | Setup for a purpose         | Environment           | Named place with its choices of form                                      |
|  [12]   | How long a thing stays      | Lifetime              | When a thing stops existing: ephemeral, expiring, or stable               |
|  [13]   | Making reality match        | Reconciliation        | Engine observes actual state and applies desired state                    |
|  [14]   | Reality moved               | Drift                 | Gap between actual resources and recorded state                           |
|  [15]   | Nginx and its kind          | Reverse proxy         | Server that takes public requests and forwards each to an app             |
|  [16]   | Site                        | Route                 | Host name and path sent to one app port, with its certificate             |
|  [17]   | Background process          | Daemon                | Program a host's own supervisor starts, keeps running, and stops          |
|  [18]   | Background work of an app   | Worker process        | Process type that handles tasks apart from HTTP requests                  |
|  [19]   | How a thing is kept running | Keep                  | Value that states start, restart, attempts, readiness, and stop           |
|  [20]   | What an app is built on     | Base                  | Ecosystem an app's source names, with its package manager and base images |

Words this design uses beside field terms:
- Radius calls a form a recipe, Score a provisioner, Humanitec a resource definition, and Crossplane a composition
- Repository, registry, and store of state are a backend's derived resources, which no field names
- Private network, DNS zones, and secret store are a backend's resources named by `network`, `zone`, and `forms`
- Keep is a word of this product, for one value that each supervisor reads in its own form

Twelve-factor states the central split: app code makes no distinction between a locally run service and a third-party one, and a deploy swaps one for another by changing a resource handle in configuration. CNCF states the same for a platform: providers maintain backing implementations, and a platform is a thin consistent layer over them. Score draws the remaining line between workload configuration an app owns and infrastructure configuration a platform owns.

### [02.2]-[SHARED_TERMS]

Terms every subject of this design uses in one meaning, each with the field's word it stands for:

| [INDEX] | [TERM]              | [MEANING]                                                             | [FIELD_WORD]                          |
| :-----: | :------------------ | :-------------------------------------------------------------------- | :------------------------------------ |
|  [01]   | Kind                | One thing a consumer declares or uses, an identity's `<kind>`         | Kubernetes `kind` of a manifest       |
|  [02]   | Level               | Layer of a declaration: backend, machine, environment, instance, app  | Score's workload and platform split   |
|  [03]   | Part                | Backing service a request names, with its member's defaults           | Backing service                       |
|  [04]   | Category            | Interface a request names: share kind, properties, spelling rule      | Resource type                         |
|  [05]   | Member              | Product filling one category (PostgreSQL, Valkey, SeaweedFS)          | Aspire hosting integration            |
|  [06]   | Form                | How one member is made in one place: `machine`, `cluster`, a vendor   | Implementation                        |
|  [07]   | Instance            | One running part, as PostgreSQL server `main`                         | Aspire server resource                |
|  [08]   | Share               | What one app receives inside an instance: database, bucket, prefix    | Aspire child database resource        |
|  [09]   | Resource            | Object a system holds and the engine manages: container, Droplet, job | OpenTofu and Pulumi resource          |
|  [10]   | Resource kind       | Closed type of resource, each served by one system                    | OpenTofu resource type                |
|  [11]   | Address             | `{ unit, kind, name }`, logical identity in plan, journal, and lock   | OpenTofu resource address, Pulumi URN |
|  [12]   | Physical identity   | Native identity a system returned: container ID, ARN, Kubernetes UID  | Pulumi `ID`, Compose resource ID      |
|  [13]   | Dependency          | Address a resource needs made first, as a container its volume        | OpenTofu `depends_on`                 |
|  [14]   | Wanted record       | Fields a system renders for one address from the resolved backend     | Kubernetes `spec`                     |
|  [15]   | Observed record     | Fields a system answered when read at this plan                       | Compose observed state                |
|  [16]   | Last-applied record | Minimal record a unit stores per address at each apply                | `kubectl` last-applied configuration  |
|  [17]   | Endpoint            | Where operations call: computer, guest, machine, cluster, vendor      | Docker context endpoint               |
|  [18]   | Concurrency limit   | Operations one endpoint runs at once                                  | Compose `--parallel`                  |
|  [19]   | Rate limit          | Calls one quota scope of a vendor takes per time                      | Vendor quota, `Retry-After`           |
|  [20]   | Operation           | One executable change of one address, after the operations it lists   | Pulumi step, Compose plan node        |
|  [21]   | Operation identity  | Ordinal of one operation inside its plan, apart from its address      | Compose plan node ID                  |
|  [22]   | Order edge          | Relation of an operation to one it waits on                           | OpenTofu graph edge, `petgraph` edge  |
|  [23]   | Action              | What an operation does, one word for plan, print, and journal         | OpenTofu `plans.Action`               |
|  [24]   | Cause               | Relation that made an operation, one per operation                    | OpenTofu action reason                |
|  [25]   | Step                | Durable step of the worker library, no engine concept                 | DBOS step                             |
|  [26]   | Plan                | Operations a pure diff yields for one run, with its basis             | OpenTofu plan, Pulumi preview         |
|  [27]   | Basis               | Inputs a plan read, compared again under lock before any mutation     | OpenTofu stale saved plan             |
|  [28]   | Unknown             | Field value no plan can know before an earlier operation's outcome    | OpenTofu unknown value                |
|  [29]   | Secret field        | Field of a `secrecy` type, never printed or logged                    | OpenTofu `sensitive`, Pulumi secret   |
|  [30]   | Write-only field    | Field a system takes and never answers back                           | CloudFormation `writeOnlyProperties`  |
|  [31]   | Replacement         | Create and delete of one address under an old and a new identity      | OpenTofu `CreateThenDelete`           |
|  [32]   | Move                | Operations taking an instance's data to another machine or form       | CloudNativePG import, `pgcopydb`      |
|  [33]   | State unit          | Partition of stored state with its own lineage, lock, and journal     | OpenTofu state, Pulumi stack          |
|  [34]   | Lineage             | Identity of a unit, drawn once at its creation                        | OpenTofu `lineage`                    |
|  [35]   | Serial              | Count a unit raises at each checkpoint                                | OpenTofu `serial`                     |
|  [36]   | Generation          | State of a unit at one serial: its snapshot and accepted entries      | NixOS generation                      |
|  [37]   | Manifest            | Versioned object of a unit: lineage, serial, holders, accepted chain  | Iceberg metadata pointer              |
|  [38]   | Journal entry       | Immutable record of one operation's request, receipt, or outcome      | Pulumi journal entry                  |
|  [39]   | Checkpoint          | Snapshot of last-applied records, then a manifest raising the serial  | Pulumi checkpoint                     |
|  [40]   | Unresolved outcome  | Outcome of an operation with no answer, apart from a failure          | Pulumi pending operation              |
|  [41]   | Lock                | Holder claim with a lease in a unit's manifest, exclusive or shared   | Kubernetes `Lease`                    |
|  [42]   | Ownership claim     | Hold of one unit on an address, apart from its mutation scope         | Kubernetes owner reference            |
|  [43]   | Ownership mark      | Tag, label, or record comment on an object naming its backend         | Alchemy `alchemy:` tag, Docker label  |
|  [44]   | Mutation scope      | Account, project, parent, and native identity an operation can change | Kubernetes field manager              |

## [03]-[KINDS]

Kinds a consumer declares or uses, each usable alone:

| [INDEX] | [KIND]      | [HOLDS]                                           | [CARRIED_BY]                | [PRODUCES]                           |
| :-----: | :---------- | :------------------------------------------------ | :-------------------------- | :----------------------------------- |
|  [01]   | Backend     | Network, each category's form, apps, environments | Engine, at apply            | Backend facts and credentials        |
|  [02]   | Machine     | Capacity alone: a vendor value or an owned host   | Engine, at apply            | Network address and endpoint         |
|  [03]   | Environment | Zone, machines, `scheduling`, `forms`, `place`    | Engine, at resolve          | Form and placement of each part      |
|  [04]   | Part        | Catalog member with its defaults and forms        | Engine, at apply            | Instances, shares, connection values |
|  [05]   | App         | Source, needs, settings, and processes            | Engine, at apply            | Image, routes, releases              |
|  [06]   | Container   | Image, values, a lifetime, and `keep`             | Engine, at apply or at once | Container value                      |
|  [07]   | Daemon      | Command a host's own supervisor runs, with `keep` | Engine, by a supervisor     | Daemon value                         |
|  [08]   | Act         | Connect, logs, exec, sandbox, and plan by name    | Engine, at once             | Sessions, reports, sandboxes         |
|  [09]   | Fixture     | Part value started for one test                   | Engine, for one scope       | Connection values                    |
|  [10]   | Worker      | Handler and its source                            | Worker library              | Background work done                 |
|  [11]   | Vendor      | Machines, code host, DNS, secrets, hosted forms   | Engine, at apply            | Vendor values and form values        |

Rules that keep kinds apart:
- No kind holds logic of another: workers know nothing of infrastructure, and daemons know nothing of containers
- Workers and daemons are uncoupled, and a daemon holds a worker only on a host with no Docker
- Kinds join through fields alone: a field of one kind accepts a plain value another kind produces, with no glue module between them
- Identity and source are required, every other field has a default, and a consumer of one kind never declares another to use it
- Each vendor integration is a vendor module a consumer imports, and a consumer passes values it produces, never an adapter for a vendor
- Daemon and keep are separate words for separate concepts: a daemon is a kind launchd on a Mac or systemd on Linux runs, and keep is a value
- Daemons and containers take the whole `keep`: `start`, `restart`, `attempts`, `ready`, and `stop`
- App processes take `ready` and `stop` of `keep` alone, since each restarts whenever it exits under every `scheduling`
- Runs of a process to completion are `once`, since workload controllers force a restart policy of always
- Instances hold no `keep`, and an instance's member holds how it is kept

Dagger shows the join: its modules accept a `Service` or `Container` of another module through a constructor argument. Aspire adds each resource kind as its own package beside one AppHost file, Radius keeps resource types apart from environments, and NixOS keeps modules apart from a machine's configuration.

Logging is the comparison for every kind: a program configures a logger once where it starts, and code logs through one interface without knowing a destination. A backend states values once where it starts, and code that needs a machine, a container, a daemon, or a worker receives one configured.

## [04]-[LEVELS]

Levels of a backend and what a declaration at each one states:

| [INDEX] | [LEVEL]     | [STATES]                                                   | [DEPENDS_ON]       |
| :-----: | :---------- | :--------------------------------------------------------- | :----------------- |
|  [01]   | Backend     | Private network and each category's form, the rest derived | Vendor credentials |
|  [02]   | Machine     | Name, and a vendor value or the host of an owned machine   | Backend            |
|  [03]   | Environment | Name, zone, machines, `scheduling`, `forms`, `place`       | Machines, catalog  |
|  [04]   | Instance    | One running part (PostgreSQL server `main`)                | Environment        |
|  [05]   | App         | Source, needs, settings, and processes                     | Environment        |

Rules that separate levels:
- Machines hold capacity alone, and a machine row names no service
- Machines are in one environment each
- Environments place instances on machines or at vendors, and own them
- Apps request a share of an instance (database on a server, bucket in a store, key prefix in a cache), never a server
- Instances outlive every app that takes a share of them, since data outlives apps and a share isolates its app
- Instances are derived from requests, and an explicit instance replaces the derived one of its member in that environment
- App rows state no instance class: a dedicated instance is a second instance whose `serves` names that app
- `place(thing, { on, replicas })` is the one placement word, and what no `place` row places the engine places by capacity and records
- Every app of a backend runs in every environment, and `apps` of an environment narrows that
- Catalog members hold every setting a writer never repeats (version policy, ports, roles, tuning, backup, metrics)
- Each level reads outputs of its dependency alone: apps read connection values, instances machine facts, machines backend facts

Score separates share from server in its default provisioners: `postgres` provisions a database on a shared instance and `postgres-instance` a dedicated one. Aspire draws the same levels as a server resource with child database resources.

Ten machines for unrelated purposes are ten machine rows and as many environments as purposes, since an environment groups machines with choices of form. `on` of a `place` row accepts a machine value, so each language's compiler checks that a named machine exists, swapping a machine edits that one value, and a hundred machine rows are a hundred values that field accepts.

```mermaid
flowchart LR
    rows["App rows"] -->|part and options| request["Request"]
    request --> choice{"Form"}
    environment["Environment rows"] -->|scheduling, forms, place| choice
    catalog["Catalog member"] -->|forms| choice
    choice -->|self-hosted, machine| placed["Instance in a container on a machine"]
    choice -->|self-hosted, cluster| scheduled["Instance as a StatefulSet in a cluster"]
    choice -->|hosted| bought["Instance at a vendor"]
    placed --> share["Share"]
    scheduled --> share
    bought --> share
    share -->|connection values| rows
```

## [05]-[GRAPH]

Every change the engine makes, to Docker, a supervisor, a machine, a share inside a part, a cluster, or a vendor, is an operation of one graph of resources.

Resources and addresses:
- Resources hold an address apart from their physical identity, so a recreate, a placement, or a vendor's new ID changes no address
- Address `unit` is the unit owning its resource, `kind` its resource kind, and `name` unique among its unit's resources of that kind
- Resource kinds form one closed set, vendor kinds included, each served by one system (Docker, Kubernetes, a supervisor, a vendor)
- Each system renders its own resources from the resolved backend and reads its endpoint into observed records
- Systems judge what they read where the read enters (Docker's error text, `launchctl` output), so the diff reads typed records alone
- Machines a vendor rents join the graph of their containers: a machine's address feeds its baseline operations, which feed its containers

Records each address holds:

| [INDEX] | [RECORD]     | [HOLDS]                                                                        | [WHEN]                   |
| :-----: | :----------- | :----------------------------------------------------------------------------- | :----------------------- |
|  [01]   | Wanted       | Fields its system renders from the resolved backend                            | Every plan               |
|  [02]   | Observed     | Docker objects, daemons, shares, cluster objects, and vendor resources as read | Every plan, never stored |
|  [03]   | Last applied | Physical identities, ownership claim, managed values, dependencies             | Stored at each apply     |

- Last-applied records hold each managed value in canonical form, each secret value sealed, and each write-only value's fingerprint
- Last-applied records seal creation-only outputs into their unit's credentials, since no live system hands one out again
- Diff is three-way: wanted against last applied finds a change, observed against last applied finds `Drifted`
- Fields a person changed by hand read as `Drifted`, and a copied label proves no configuration equal
- Kubernetes observation reads the live object, and a server-side apply dry-run under Zirbana's field manager renders the wanted one as stored
- Kubernetes diffs so compare like with like and stay pure like every other kind
- Endpoints made by an earlier operation of the same plan (a machine not yet created) are a deferred observation, never an absence or a read failure

## [06]-[ENDPOINTS]

Each operation runs against one endpoint, which holds its concurrency limit, and each vendor call takes the rate limits of its quota scopes:

| [INDEX] | [ENDPOINT]    | [CALLS]                                    | [CONCURRENCY]                    | [RATE]                     |
| :-----: | :------------ | :----------------------------------------- | :------------------------------- | :------------------------- |
|  [01]   | This computer | Supervisor, engine folder, Docker on Linux | This computer's processors       | None                       |
|  [02]   | Lima guest    | Docker in a Mac's guest, the guest by Lima | Guest's processors               | None                       |
|  [03]   | Machine       | One SSH connection, Docker by `dial-stdio` | Machine's processors             | None                       |
|  [04]   | Cluster       | Kubernetes API, by server-side apply       | Its servers' processors          | API server's `Retry-After` |
|  [05]   | Vendor        | One vendor account and region              | Vendor's stated concurrent calls | Each quota scope's rate    |

- Concurrency is a `tokio::sync::Semaphore` per endpoint, and an operation changing the guest itself (start, resize, restart) takes every permit of it
- Docker's API takes one exec channel per request on a machine's one SSH connection, which sshd's `MaxSessions` of 10 caps before its tailnet join alone
- Rate is a `governor` keyed rate limiter per quota scope the vendor states (account, token, endpoint), apart from concurrency, as Cloudflare's
- Each vendor call takes every quota scope it falls under
- Answers `429` and `503` carrying `Retry-After` hold the limiter of the scope that answered, or their cluster's, until the time each names
- `apply --parallel <n>` lowers every endpoint's concurrency limit to `n`, never a rate limit, and `plan` reads each endpoint under the same limit
- Operations of one endpoint wait on no other endpoint's limit, so a slow vendor holds back no container

## [07]-[OPERATIONS]

`Operation { id, address, action, cause, after, scope }` is one executable change of one address:
- `id` is its operation identity, an ordinal that is `Copy` for `petgraph`'s `DiGraphMap`
- `after` lists the operations it waits on, its order edges, drawn from dependencies and from its change's expansion
- `scope` is its approved mutation scope: vendor account, project, parent, and native identity
- Journal entries name an operation by its address and action beside its ordinal, since an ordinal holds inside one plan alone

Actions, one vocabulary for plan, print, and journal:

| [INDEX] | [ACTION]  | [DOES]                                                            |
| :-----: | :-------- | :---------------------------------------------------------------- |
|  [01]   | `Read`    | Reads an address the plan deferred, or a pending request's result |
|  [02]   | `Create`  | Makes a resource and records its physical identity                |
|  [03]   | `Update`  | Changes a resource in place                                       |
|  [04]   | `Gate`    | Waits until a resource passes its readiness                       |
|  [05]   | `Cutover` | Repoints connections from one physical identity to another        |
|  [06]   | `Copy`    | Copies stored data from a source to its target                    |
|  [07]   | `Verify`  | Compares a copy with its source                                   |
|  [08]   | `Fence`   | Stops a source's writes at its server                             |
|  [09]   | `Delete`  | Removes a resource, or retires one holding data                   |
|  [10]   | `Import`  | Records an existing resource's physical identity under an address |
|  [11]   | `Forget`  | Drops an address from state and leaves its resource in place      |

Causes, one variant per relation:

| [INDEX] | [CAUSE]               | [RELATION]                                               |
| :-----: | :-------------------- | :------------------------------------------------------- |
|  [01]   | `Absent`              | Wanted and never applied                                 |
|  [02]   | `Changed { paths }`   | Wanted fields differ from last applied at those paths    |
|  [03]   | `Immutable { paths }` | Changed paths its kind fixes at create, so a replacement |
|  [04]   | `Drifted { paths }`   | Observed fields differ from last applied at those paths  |
|  [05]   | `Moved { from }`      | Operation of a move, naming its source's address         |
|  [06]   | `Restored { to }`     | Operation of a restore act, naming the time it restores  |
|  [07]   | `Unwanted`            | Last applied and no longer wanted                        |
|  [08]   | `Pending`             | Request journaled with no outcome                        |
|  [09]   | `InputReplaced`       | Resource of an input address replaced in this plan       |
|  [10]   | `InputUnknown`        | Input holding an unknown value at plan                   |
|  [11]   | `Expired`             | Lifetime or deadline passed                              |

- Delete of a resource holding data retires it: access revoked, data, volume, and backups kept until a stated delete
- Plans print each operation by its action's word in lower case, grouped by address, and an unchanged address yields no operation and prints nothing
- Printing names a create and a delete of one address a replacement, stop first or start first, so no second vocabulary exists

## [08]-[VALUES]

Fields carry what a plan knows of them and how a plan shows them:
- `Value<T>` is `Known(T)` or `Unknown { from, path }` per field, `from` naming the operation whose outcome supplies it
- Bodies holding one unknown field still diff their known fields at plan, and the unknown one takes cause `InputUnknown`
- Plans print an unknown field by its path and the address that supplies it
- Secret fields hold `secrecy` types, so no value carries a sensitivity flag, and a plan prints a changed secret field by its path alone
- Write-only paths come from each kind's lifecycle facts (AWS `writeOnlyProperties`, Azure `x-ms-secret`), never from a flag on a value
- Diffs of a write-only path compare its fingerprint in the last-applied record, since no read returns it
- Creation-only outputs (a Stripe signing secret, a Tailscale auth key) are sealed into their unit's credentials by the `Create` that returns them

## [09]-[PLAN]

`plan` runs five stages and mutates nothing:
1. Resolution reads the document into the resolved backend: forms, defaults, placement, processes, and the order edges a kind needs
2. Rendering has each system write its wanted records from the resolved backend
3. Observation reads each endpoint under its concurrency limit into observed records, and defers each endpoint an earlier operation makes
4. Diff is one pure function per resource kind, `(wanted, observed, last applied) -> Option<(Change, Cause)>`, an unchanged resource yielding none
5. Expansion turns each change into its ordered operations, joined into one `DiGraphMap` whose cycles `petgraph` refuses

Order edges a kind needs hold between its resources: a volume before its container, a server's gate before its pooler, a removed container before a create of its name.

Basis holds every input a plan read:
- Document digest, engine and description versions, and each artifact digest
- Each read unit's `(lineage, serial)`
- Each planned address's digest over the fields its diff read, never a whole endpoint

Stale-plan check, in order:
1. `apply` takes an exclusive claim on each unit it mutates and a shared claim on each unit it only reads
2. It reads each basis input again, and a difference refuses the plan as stale, naming each input, and asks for a new plan
3. It checks each native precondition (`If-Match` of an `ETag`, `resourceVersion`, UID) immediately before the mutation it guards

- Units a plan only reads are pinned by `(lineage, serial)`, so an app apply resting on an `account` generation another run replaced fails as stale
- Native preconditions stand beside the basis, since a lock on stored state fences no other writer at a vendor

Operations whose inputs held unknowns render again from committed outcomes before their call:
- New renders fill values or drop work
- Renders adding a resource, a replacement, a destructive action, or an order edge fail their operation as inconsistent and ask for a new plan

## [10]-[WALK]

`apply` walks the plan's graph:
- Ready operations are those of in-degree zero, in `petgraph`'s topological order
- Each operation takes a permit of its endpoint, and at a vendor a token of each quota scope's limiter, before its call
- Each mutation writes its `Request` entry before its call and its `Outcome` after
- Failed operations block their dependents, independent branches finish, and every failure is reported together
- Deletes follow the dependencies recorded at the last apply joined with the wanted graph, so a removed resource deletes after its dependents
- Deletion order needs no wanted record, so a container deletes before its removed volume and a share before its removed server
- Operations that pause an instance's writes wait for their environment's window, and `apply` ends before them with each recorded waiting
- Runs at the window's hour plan again from the recorded outcomes and resume each waiting operation

## [11]-[JOURNAL]

Each unit keeps its state in the state bucket or in its file form, as a manifest, a journal of entries, and checkpoints:
- Units are the backend's own resources (`account`), each machine, each environment, each app in each environment, and each app's artifacts
- Lineage of a unit is drawn once at its creation, and its serial rises at each checkpoint
- Manifest is one versioned object of lineage, serial, holder claims, the accepted chain of entries, and checkpoint, written under `If-Match`
- Entries are immutable objects `journal/<serial>/<id>`, each id drawn once, written under `If-None-Match`, and accepted once a manifest write appends their id to the chain
- Entries outside the chain, from a run stopped between both writes, are read past and removed at the next checkpoint

Entries of one operation:

| [INDEX] | [ENTRY]   | [HOLDS]                                                              | [WRITTEN]                  |
| :-----: | :-------- | :------------------------------------------------------------------- | :------------------------- |
|  [01]   | `Request` | Operation, idempotency key, request fingerprint, valid until         | Before each mutation       |
|  [02]   | `Receipt` | Operation, the system's handle of an asynchronous call               | Before polling that handle |
|  [03]   | `Outcome` | Operation, `Applied { physical id, record }`, `Failed`, `Unresolved` | Once the operation closes  |

- `Request` holds the key its vendor takes: Cloud Control `ClientToken`, valid 36 hours, or Stripe's `Idempotency-Key`
- `Receipt` holds Cloud Control's `RequestToken`, ARM's `Azure-AsyncOperation`, or a DigitalOcean action
- Timeouts and lost answers close as `Unresolved`, never `Failed`, since the call can have changed its system

Generations:
- Each apply checkpoints every unit it mutated once its walk over that unit ends, with or without failures
- Checkpoints write the snapshot of every last-applied record, then a manifest raising the serial, which opens the next generation
- That manifest carries each `Request` with no `Applied` or `Failed` outcome into the new chain, with its `Receipt` and a recorded `Unresolved`
- Entries below that serial are pruned after, and recovery reads the chain of the manifest's serial alone

Recovery of each `Request` with no `Applied` or `Failed` outcome, a recorded `Unresolved` among them:
1. Plan a `Read` with cause `Pending`
2. Replay the request inside its key's validity, poll its receipt, find its ownership mark, or import a recorded physical identity
3. Leave the operation `Unresolved` where no evidence remains, start no operation over its mutation scope, and stop the run naming it

Replacement of a resource whose creation-only output was lost runs only through a plan a person approves, never as recovery.

## [12]-[LOCKS_AND_OWNERSHIP]

Locks guard every unit an apply reads or mutates:
- Locks are holder claims with a lease, held through the apply: exclusive in a mutated unit's manifest, shared in an object of its own per unit read
- Exclusive claims wait on shared ones, so an environment apply waits on the app applies reading it, which run beside each other
- `account` takes an exclusive claim only when it changes
- Holders renew their lease, and a holder that cannot renew starts no further operation
- New holders wait a full lease past the last renewal, since a state write fences no vendor call
- New holders then recover each outstanding `Request` before any operation over its mutation scope

Ownership divides into what a unit holds and what an operation may change:
- Ownership claim is logical: the unit owning an address
- Mutation scope is physical: vendor account, project, parent, and native identity an operation's call reaches
- Ownership marks go wherever a vendor holds tags, labels, a description, or a record comment, as Docker labels and Alchemy's `alchemy:` tag do
- Plans meeting another backend's mark refuse that object by name, and `zirbana adopt` plans its `Import`
- Shared native documents (a tailnet policy file, a zone's settings) hold one owned fragment per backend
- Fragments are written through their vendor's conditional write (`ETag`), which keeps every other fragment
- Untaggable objects take a durable ownership claim, an import of their native identity, or vendor-enforced uniqueness, read at `plan`
- `check` reads one definition offline and judges no second backend

## [13]-[REPLACEMENTS_AND_MOVES]

Each change expands into ordered operations:

| [INDEX] | [CHANGE]                   | [OPERATIONS]                                                                               |
| :-----: | :------------------------- | :----------------------------------------------------------------------------------------- |
|  [01]   | New resource               | `Create`, `Gate`                                                                           |
|  [02]   | Changed in place           | `Update`, `Gate`                                                                           |
|  [03]   | Replace, stop first        | `Delete` of the old identity, `Create`, `Gate`                                             |
|  [04]   | Replace, start first       | `Create`, `Gate`, `Cutover`, `Delete` of the old identity                                  |
|  [05]   | Move of stored data        | `Create` target, `Copy`, `Fence` source, `Copy` of the rest, `Verify`, `Cutover`, `Delete` |
|  [06]   | Existing resource taken in | `Import`                                                                                   |
|  [07]   | No longer wanted           | `Delete`                                                                                   |

Replacements:
- Start first holds where no host port or one-holder volume forbids a second copy, stop first elsewhere, which is Uncloud's rule
- Replacements keep both physical identities of one address until the old one retires
- Crashes between a create and its delete leave both resources recorded, never one unrecorded

Moves:
- Changed machines or forms of a stateful instance are a move the plan derives, its merge the consent, and no `moves` row exists
- Each operation of a move takes cause `Moved { from }`, and the engine records source and target apart from later definition changes
- `Create` and the first `Copy` run at the apply after the merge, and `Fence`, the `Copy` of the rest, `Verify`, and `Cutover` wait for the window
- `Verify` compares the target with the fenced source, so no write lands between `Fence` and `Verify`, and a failed `Verify` stops before `Cutover` with every record in the source
- Processes whose connection values change take their replacement with cause `InputReplaced`, held from connecting until `Verify` passes
- Final `Delete` retires the source: its processes go, and its volume and backups stay until `zirbana delete <instance>` after the target's first tried restore
- Outcomes of a move's operations are its recorded phase, so an interrupted move resumes at its first operation with no outcome
- Diffs that revert the change while its move is unfinished are refused by name
