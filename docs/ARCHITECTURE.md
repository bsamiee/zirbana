# [ARCHITECTURE]

Pieces of the product, the language each is written in, how one implementation reaches every language, and where each piece sits in the repository.

## [01]-[FORM]

Logic exists once: in the engine, in the relay and the gateway it deploys, and in the worker library. Each language gets a declaring package that writes one document for the engine, a typed file each app reads, and a worker library for code inside an app:

```mermaid
flowchart TB
    subgraph languages["Per language, generated or thin"]
        declaring["Declaring package: kernel by hand, builders generated"]
        reading["App file per app: typed names of its variables"]
        worker["Worker library: builder, dispatch, cancellation"]
    end
    subgraph rust["Written once, in Rust"]
        document["Document: every shape a consumer can state"]
        engine["Engine: plan, diff, walk, build, lifetimes, operations"]
        state["State: manifest, journal, checkpoints, locks"]
        core["Worker core: polling, leases, retry, acknowledgment, shutdown"]
        relay["Relay: vendor events, webhooks, mail, push"]
        gateway["Gateway: API keys, model calls"]
    end
    document -->|description binds builders| declaring
    declaring -->|one written document| engine
    engine -->|names and types| reading
    core -->|native binding| worker
    engine --> state
    engine -->|deploys| relay
    engine -->|deploys| gateway
    engine --> guest["Lima, for Docker on a Mac"]
    engine --> docker["Docker Engine API and BuildKit"]
    engine --> machines["Machines, over SSH"]
    engine --> cluster["K3s, through the Kubernetes API"]
    engine --> vendors["Vendor APIs, through each vendor's client"]
```

Language integrations stay thin:
- Declaring packages hold a hand-written kernel and generated plain-data builders
- App code reads environment variables through names its app file types in its own language
- Worker bindings hold the only per-language code: calling handlers, limiting concurrency, and cancelling in that language's own way
- Bindings sit over a core that holds polling, retry, and leases

Forms real projects use, and the verdict here:

| [INDEX] | [FORM]                             | [USED_BY]              | [VERDICT]                                                                 |
| :-----: | :--------------------------------- | :--------------------- | :------------------------------------------------------------------------ |
|  [01]   | Engine, schema, generated packages | Pulumi, Dagger, Aspire | Chosen: logic sits in engine, and a language's package holds none         |
|  [02]   | Live protocol to its engine        | Pulumi, Aspire         | Refused for declaring: handles and callbacks, where a declaration is data |
|  [03]   | Program that writes one document   | AWS CDK, synthesizing  | Chosen for declaring: nothing stays open between definition and engine    |
|  [04]   | Library carried by a host          | AWS CDK through jsii   | Refused: every language needs Node underneath, and imports are slow       |
|  [05]   | Native core bound in process       | Temporal, Encore       | Chosen for worker library alone, where code runs inside an app            |
|  [06]   | Library in one language            | SST, Alchemy           | Refused: other languages get nothing, or a second implementation          |
|  [07]   | WebAssembly component              | None read              | Refused: no subprocess, and no .NET host exists                           |

Forms [01], [03], and [05] meet in one Rust workspace. An engine as its own program suits declaring and acting, where a consumer's program runs briefly and Docker, SSH, and vendor APIs do the work. A core bound into a process suits workers, where code runs as long as its app does and a second program beside each app is a burden.

Files call that program the engine. Its binary is `zirbana` of package `zirbana-cli` in `crates/interface/cli`, as Typst, Wasmtime, SQLx, and Diesel name theirs: `zirbana` on crates.io is the Rust declaring package, and `engine` names a library in Rust.

## [02]-[ENGINE]

### [02.1]-[STAGES]

Stages a document passes through, and the crate owning each:

| [INDEX] | [STAGE]    | [CRATE]          | [IGNORES]                    |
| :-----: | :--------- | :--------------- | :--------------------------- |
|  [01]   | Emit       | `cli`            | What a document means        |
|  [02]   | Check      | `document`       | Any real system              |
|  [03]   | Resolve    | `plan`           | How a resource is made real  |
|  [04]   | Observe    | System crates    | Language that wrote it       |
|  [05]   | Diff       | System crates    | Every other kind             |
|  [06]   | Plan       | `deployment`     | How each system calls        |
|  [07]   | Apply      | `deployment`     | Definition that wrote it     |
|  [08]   | Operations | `cli`, `session` | Declarations not yet applied |
|  [09]   | Lifetimes  | `deployment`     | What a thing is for          |

What each stage takes and gives:

| [INDEX] | [STAGE]    | [TAKES]                                                   | [GIVES]                                                        |
| :-----: | :--------- | :-------------------------------------------------------- | :------------------------------------------------------------- |
|  [01]   | Emit       | Definition file                                           | Document its own language wrote                                |
|  [02]   | Check      | Document                                                  | Typed document, or refusals by path                            |
|  [03]   | Resolve    | Document, host OS, earlier placements, machine capacities | Resolved backend with its order edges                          |
|  [04]   | Observe    | Resolved backend, endpoints                               | Wanted and observed records per address                        |
|  [05]   | Diff       | Wanted, observed, last applied                            | Changes, each with its cause                                   |
|  [06]   | Plan       | Changes, state                                            | Operation graph and its basis                                  |
|  [07]   | Apply      | Operation graph, basis                                    | Outcomes journaled per unit                                    |
|  [08]   | Operations | Name                                                      | Session, logs, or a sandbox                                    |
|  [09]   | Lifetimes  | Things with a stated end, logs, engine copies, snapshots  | `Delete` or pause, cause `Expired`, and trims, by housekeeping |

Check and plan:
- `document` decodes strictly and stops at the first malformed value, naming its path
- Decoded documents then run their independent checks, every refusal reported together
- Plan holds the product's value: member defaults, the form per environment, and placement on machines
- `plan` is pure: one document gives one resolved backend with no network call, and every rule is tested without a machine
- `plan` takes the host OS, earlier placements, and machine capacities as values
- Part versions come from this release's catalog, never from a registry read
- Values needing a machine fact (a part's memory tuning) are computed as their container starts
- Stages declare only the fields they decide, a default needing no context being the stated type's own
- Absences a later owner fills stay absent (a stop signal, which each supervisor sends itself)
- Resolved containers and daemons are the document's types with each field `plan` decides as a type parameter: `keep`, `scope`, and machine
- Resolved `keep` is `Keep<Start, Restart, NonZero<u16>>`, its last parameter the port of an `{ http }` probe
- Plans name the order edges a kind needs: a volume before its container, a server's gate before its pooler

Observe, diff, and apply:
- Each system crate renders its own objects from the resolved backend and reads its endpoint into observed records
- System crates judge what they read where the read enters: a registry's answer, Docker's version and refusals, `launchctl` text
- Diff is one pure function per kind, `(wanted, observed, last applied) -> Option<(Change, Cause)>`
- Each change expands into ordered operations, and an unchanged resource into none
- `deployment` composes every system, `state`, and bootstrap: it assembles the plan, walks it, writes the journal, and recovers
- Standalone `plan` mutates no live system and no state
- Endpoints that exist only after an earlier operation (a machine not yet created) are deferred observations, never an absence or a read failure

Engine keeps no copy of a document between commands. Each command that starts from a definition emits again, and an act by name finds its backend and state by running the definition again; `sandbox`, a bare fixture, and housekeeping run without a definition.

### [02.2]-[OPERATIONS]

Every change the engine makes, to Docker, a supervisor, a machine, a share inside a part, a cluster, or a vendor, is an operation of one graph:

| [INDEX] | [NAME]                           | [IS]                                                                                                 |
| :-----: | :------------------------------- | :--------------------------------------------------------------------------------------------------- |
|  [01]   | `Address`                        | `{ unit, kind, name }`, identity across plan, journal, print, and lock, apart from placement         |
|  [02]   | `ResourceKind`                   | Unit enum in `plan` of every object kind, vendor kinds included, each served by one system crate     |
|  [03]   | `PhysicalId`                     | Native identity a system returned (container ID, Droplet ID, ARN, Kubernetes UID), per address       |
|  [04]   | `OperationId`                    | Ordinal of one executable operation inside its plan, `Copy` for `petgraph`'s `DiGraphMap`            |
|  [05]   | `StateUnit`, `Lineage`, `Serial` | Unit of state, its identity drawn once, and a count raised at each checkpoint                        |
|  [06]   | `Endpoint`                       | Where an operation runs: this computer, a Lima guest, a machine, a cluster, a vendor account, region |

Resources and operations:
- Bodies stay in each system crate, and `deployment` holds the closed `Resource` enum over them
- Each system's object constructor sets its address from its own body, so a `Resource` unlike its `ResourceKind` is unstatable
- `Operation { id, address, action, cause, after, scope }`: `after` lists what it waits on, `scope` its approved mutation scope
- `Action` names what an operation does, apart from an act a person or agent runs
- `Action` is the one vocabulary of plan, print, and journal: `Read`, `Create`, `Update`, `Gate`, `Cutover`, `Copy`, `Verify`, `Fence`, `Delete`, `Import`, `Forget`
- `Cause` holds one variant per relation: `Absent`, `Changed`, `Immutable`, `Drifted`, `Moved`, `Restored`, `Unwanted`, `Pending`, `InputReplaced`, `InputUnknown`, `Expired`
- Printing groups operations by address and names a create and a delete of one address a replacement
- Replacements keep both physical identities of one address until the old one retires, so a crash leaves no unrecorded object

Changes expand into ordered operations:

| [INDEX] | [CHANGE]                 | [OPERATIONS]                                                                               |
| :-----: | :----------------------- | :----------------------------------------------------------------------------------------- |
|  [01]   | New resource             | `Create`, `Gate`                                                                           |
|  [02]   | Changed in place         | `Update`, `Gate`                                                                           |
|  [03]   | Replace, stop first      | `Delete` of the old identity, `Create`, `Gate`                                             |
|  [04]   | Replace, start first     | `Create`, `Gate`, `Cutover`, `Delete` of the old identity                                  |
|  [05]   | Move of stored data      | `Create` target, `Copy`, `Fence` source, `Copy` of the rest, `Verify`, `Cutover`, `Delete` |
|  [06]   | Existing object taken in | `Import`                                                                                   |

Start first or stop first is a fact of each kind's lifecycle: a host port, a one-holder volume, or a name the vendor holds unique forces stop first, and start first holds elsewhere.

Moves verify the target against the fenced source, so no write lands between `Verify` and `Fence`, and a failed `Verify` stops before `Cutover` with every record still in the source.

Releases are operations of this graph: `Gate` before a switch, `Cutover` draining the old identity's long-lived connections, and rollback as a plan to a release `state` records.

Values and records:
- `Value<T>` is `Known(T)` or `Unknown { from: OperationId, path }` per field, so a body with one unknown field still diffs its known fields
- Values known only at apply (a password, an address) are `Unknown`, never text
- Secret fields hold `secrecy` types, and write-only paths come from each kind's lifecycle facts, so no value holds a sensitivity flag
- Live systems are read each plan: Docker objects, daemons, shares, cluster objects, and vendor resources
- Diff is three-way over the last applied values field by field, so a field changed by hand reads as `Drifted { paths }`
- Copied labels prove no configuration equal, so `state` keeps the last applied values
- Deletion order joins the dependencies recorded at the last apply with the wanted graph, so a removed resource deletes after its dependents

Plan basis and apply:
- Basis holds the document digest, engine and description versions, each artifact digest, and each read unit's `(lineage, serial)`
- Basis holds each planned address's digest over the fields its diff read, never a whole endpoint
- Apply takes its locks, checks the basis, then checks each native precondition (ETag, `resourceVersion`, UID, `If-Match`) before its mutation
- Operations whose inputs held `Unknown` render again from committed outcomes before their call, filling values or dropping work
- Re-renders adding a resource, a replacement, a destructive action, or a new order fail that operation and ask for a new plan

Walk:
- Graph is `petgraph`'s `DiGraphMap<OperationId, ()>`, its cycle check and topological order from `petgraph`, its ready set from in-degree
- Concurrency is a `tokio::sync::Semaphore` per endpoint: the processor count for a Docker endpoint, one guest operation at a time
- Vendor rates are a `governor` keyed rate limiter per quota scope the vendor states (account, token, endpoint), apart from concurrency
- Each vendor call takes every quota scope it falls under
- Failed operations block their dependents, and independent branches finish and report every failure together
- Removed containers free their name before a create takes it

Placement:
- One requirements model holds machines' allocatable memory, CPUs, GPUs, and disk, things' requests, place rows, and earlier placements
- Vendor machines' capacity comes from generated size tables of every compute vendor, and an owned machine's or an unlisted size's from a `Read`
- Machine placement filters feasible machines, then ranks them, Nomad's feasibility then ranking
- Each placement is recorded at the apply that makes it and read back, so a later machine or release moves nothing running
- Under `'cluster'` requirements become pod requests, spread constraints, and required node affinity, and the engine records the node Kubernetes chose
- Stateful instances keep their volume's node binding
- Machines a vendor rents and the containers placed on them form one graph, so one plan shows the chain

### [02.3]-[SYSTEMS]

System crates make resources real: each renders, observes, diffs, and calls for its own kinds:

| [INDEX] | [CRATE]      | [REACHES]                             | [THROUGH]                                    | [OWNERSHIP_MARK]           |
| :-----: | :----------- | :------------------------------------ | :------------------------------------------- | :------------------------- |
|  [01]   | `docker`     | Containers, volumes, networks, files  | `bollard`, local or by `dial-stdio` over SSH | Labels on each object      |
|  [02]   | `image`      | Snapshots, images, registries         | `gix`, BuildKit's `Control.Solve`, `reqwest` | Snapshot ref, image digest |
|  [03]   | `kubernetes` | K3s and its workloads                 | `kube`, server-side apply                    | Field manager              |
|  [04]   | `machine`    | Linux host's baseline, tailnet join   | SSH, one converge path                       | Register of written files  |
|  [05]   | `supervisor` | Daemons, timers, here or on a machine | Property lists of launchd, units of systemd  | Those files                |
|  [06]   | `shares`     | Shares inside a running part          | SQL, Valkey ACL, `aws-sdk-s3`                | Part itself                |
|  [07]   | `vendors`    | Anything behind a vendor API          | Each vendor's client                         | Tag, label, or comment     |
|  [08]   | `ssh`        | Every machine, for rows [01] to [05]  | One `russh` client                           | None                       |

Reading live systems:
- Live systems are asked what exists, and labels, marks, and registered files say what the product owns
- Docker objects hold a project label, a config-hash label, and an image-digest label, which is Docker Compose's model
- Config hashes are taken over RFC 8785 bytes of the create request in place of Compose's Go encoding
- `docker` builds each create body, takes its config hash, and compares both with the labels it read
- `docker` reads a running container's file through Docker's archive API, and writes one staged beside its path, then moved by `mv -f`
- Kubernetes observation reads the live object, and the diff compares it with the wanted object as the server would store it
- Server-side apply dry-runs under Zirbana's field manager render that wanted object
- No controller loop runs inside the engine
- Housekeeping is a run `deployment` composes: `docker` reads containers, `supervisor` daemons and logs, `image` snapshots and roots
- Each thing past its end plans as a `Delete` with cause `Expired`, a pausing sandbox as the `Update` that checkpoints it
- Engine's helper containers (a probe's, a connection count's, a closure reading's) end with their own command
- Housekeeping removes each helper no longer running

Machines:
- Machine baselines under `scheduling: 'machine'` are fixed: Docker Engine, Git, `tailscaled`, the engine's housekeeping timer, and daemon units
- `docker` installs Docker Engine by Docker's own convenience script at a pinned version, on this computer, a Lima guest, or a machine
- `machine` calls that install for its baseline, and offers no general package or file management
- One SSH converge path serves rented and owned machines, and the baseline rises with each release of the product
- Cloud-init on a rented machine installs the access key, the host key the engine generated, and `sudo`, at its first boot alone
- Google Cloud's Debian image runs Google's guest agent and no cloud-init, and the agent writes and publishes the machine's host keys
- First-boot fields (`user_data`, `ssh_keys`) are create-only inputs of their kind's lifecycle, and a later key is a marked file of the baseline
- Machines join the tailnet with their container subnets through their auth key
- Deploying computer and CI join the tailnet and reach a machine by its Tailscale SSH rules
- Files reach a machine on an exec channel's standard input, staged by `mktemp` beside their path, checked for their byte count, then moved by `mv -f`
- Steps needing root run through one wrapper of `ssh`: as written under `root`, through `sudo -n` under any other user, and no SFTP client enters
- `ssh` is one client for everything: `bollard`'s own SSH route starts the system `ssh` program
- Engine hands `bollard` a custom transport, a local Unix stream or `docker system dial-stdio` on a `russh` exec channel per request
- Each transport names the API version on each path
- `supervisor` writes property lists and units itself: `service-manager` runs on the local host alone, loads through `launchctl load`, and reads no drift
- `supervisor` renders each property list through `plist` over `serde` and each unit, and writes the files and the housekeeping timer

Builds:
- `image` turns each app's build recipe into a typed build plan written as LLB, and no consumer writes a build file
- Each build is one `Control.Solve` of BuildKit over gRPC on the building daemon's own socket, with no helper program and no session
- `image` writes a working tree's snapshot as one Git tree object limited by pathspecs to the paths builds need
- Snapshots touch no index, branch, or stash of a user
- `image` writes ref `refs/zirbana/snapshots/<tree>` and serves the repository on a loopback port with `git daemon`
- Machines' daemons reach that port by an SSH remote forward
- `gix` writes that snapshot through its own filter pipeline, where `git2` runs no external filter
- Folders inside a Git repository are snapshotted within it, a Jujutsu workspace through `jj`, and other folders under their ignore files
- Builders fetch the snapshot with Git from its `git://` URL
- Closures of pnpm and Cargo are read from the snapshot's manifests and lockfile, of uv and .NET by that tool's command in a container of its base
- `image` runs that command in a helper container with the files it reads uploaded
- Container readings of a closure are kept under a hash of the image, the command, and the bytes of each file read
- `image` builds and pushes, and `deployment` orders it before the container and hands `docker` the image's digest
- Under `'machine'` an app image reaches a machine through a registry on the deploying computer, tunnelled by an SSH remote forward
- Under `'cluster'` a node's Docker serves sandboxes alone: the deploying computer's daemon builds its platform's images, a node's BuildKit pod another's
- `image` writes each image as an archive into `agent/images/` of up to 2 nodes over `ssh`, and K3s's embedded registry serves it to the rest

Shares:
- Shares are kinds of the graph, and each member's procedure is a module of `shares`
- `shares` reads each share a running part holds into observed records, diffs it, and runs its operations
- `shares` connects at an address `deployment` opens: a loopback port here, an `ssh` forward to a machine, or a `kubernetes` port forward
- PgBouncer's limits file and the proxy's routers file are `docker` kinds whose bytes `shares` renders
- `docker` compares those bytes with the ones Docker's archive API reads, writes them, and sends the signal their part reloads on
- Work schemas are shares of PostgreSQL, installed through the worker's installer
- Copies' failover is a module of `shares` beside its share procedure, run as `zirbana instance-manager` in each copy, its lease through the state bucket's client or `kube`

### [02.4]-[STATE]

Stored state has one owner, the `state` crate:

| [INDEX] | [STORED]                                                       | [WHY_NO_LIVE_SYSTEM_ANSWERS]                                           |
| :-----: | :------------------------------------------------------------- | :--------------------------------------------------------------------- |
|  [01]   | Physical identities, ownership claim, dependencies per address | Removed resources delete in recorded order, and untagged ones are lost |
|  [02]   | Last applied managed values, each secret value sealed          | Three-way diff, since a copied label proves no equal configuration     |
|  [03]   | Creation-only outputs, sealed into the unit's credentials      | No live system hands out a credential twice                            |
|  [04]   | Journal per unit                                               | Interrupted runs recover from what they recorded                       |
|  [05]   | History                                                        | Retired marks, held majors, and which unit was applied at which commit |
|  [06]   | Manifest per unit, with its lock holder                        | Concurrent runs must be refused                                        |

Forms and keys:
- Stored state takes one manifest in either form: files under the user's home, or one bucket through its vendor's own client and conditional writes
- File form serves `local` alone
- Environments with machines keep their state in a bucket at the hosted object storage form the backend's `forms` names
- CI runs hold no person's files, and state never sits on a store its own graph creates
- Bucket form seals each object through `age` to each operator's X25519 recipient and to CI's, and no root key exists apart from them
- Generated credentials and records belong to their owning unit
- `state` opens a bucket it is handed, and `deployment`'s bootstrap creates it

Bootstrap opens state in one acyclic order:
1. Inputs: the state store's credential and the operator's or CI's age identity, from CI's repository secrets or the operator's keychain
2. Bucket: opened with that credential
3. Secrets: the self-hosted secret store's records, sealed to each operator and to CI, open by that identity
4. State: sealed objects open by the same identity

Journal per unit:
- `manifest` is one versioned object holding lineage, serial, holder claims, the accepted chain of entries, and checkpoint, written under `If-Match`
- Entries are immutable objects `journal/<serial>/<id>`, each id drawn once, written under `If-None-Match`
- Entries are accepted once a manifest write appends their id to the chain
- Entries outside the chain, from a run stopped between both writes, are read past and removed at the next checkpoint
- `Request { operation, idempotency key, request fingerprint, valid until }` is accepted before its mutation starts, holding the key the vendor takes
- `Receipt { operation, receipt }` records an asynchronous operation's handle before polling
- `Outcome` closes each operation as `Applied`, `Failed`, or `Unresolved`, and a timeout or lost answer is `Unresolved`, never `Failed`
- Checkpoints write the snapshot, then a manifest raising the serial, and entries below that serial are pruned after
- Checkpoints carry each `Request` with no `Applied` or `Failed` outcome into the new chain, with its `Receipt` and a recorded `Unresolved`
- Recovery reads the chain of the manifest's serial alone
- Requests with no `Applied` or `Failed` outcome, a recorded `Unresolved` among them, plan a `Read` with cause `Pending`
- Recovery runs by replay, by receipt, by ownership mark, or by import
- Operations with no evidence left stay `Unresolved`, the run stops naming them, and no operation over their mutation scope starts
- Replacing an object whose creation-only output was lost takes a plan a person approves, never automatic recovery
- Buckets refusing conditional writes (B2 answers 501) are refused at bootstrap by name

Locks and ownership:
- Locks are holder claims with a lease, held through the apply: exclusive in a mutated unit's manifest, shared in an object of its own per unit read
- Exclusive claims wait on shared ones, so an environment apply waits on app applies reading it, which run beside each other
- Units a plan only reads are also pinned by `(lineage, serial)` in its basis
- `account` unit locks only when it changes
- Holders start no operation once their lease cannot be renewed, and a new holder waits a full lease past the last renewal
- New holders recover each outstanding `Request` before any operation over its mutation scope, since an expired lease proves no vendor call ended
- Logical ownership (the unit owning an address) is apart from physical mutation scope (vendor account, project, parent, native identity)
- Ownership marks go wherever the vendor holds tags, labels, a description, or a record comment
- Plans meeting another backend's mark refuse the object by name, and `adopt` is the command planning an `Import` of it
- Shared native documents (a tailnet policy file, a zone's settings) hold one owned fragment per backend, written under the vendor's ETag
- Untaggable objects need a durable ownership claim, an import of their native identity, or vendor-enforced uniqueness, read at `plan`

Containers' expiry is a label on each and their renewed deadline a file of the engine's folder, never a record of `state`.

## [03]-[VENDOR_LAYER]

### [03.1]-[CLIENTS]

Zirbana integrates each vendor's API itself in Rust, its client from the first source a vendor holds:

| [INDEX] | [SOURCE]                 | [VENDORS]                        | [CLIENT]                                                        |
| :-----: | :----------------------- | :------------------------------- | :-------------------------------------------------------------- |
|  [01]   | Smithy                   | AWS                              | `aws-sdk-cloudcontrol`, else a service SDK                      |
|  [02]   | S3 API                   | R2, S3, B2, SeaweedFS, RustFS    | `aws-sdk-s3` per endpoint, `aws-sdk-iam` for SeaweedFS          |
|  [03]   | Protobuf                 | Google Cloud                     | `google-cloud-*`, their pagination, operations, retries         |
|  [04]   | Discovery                | Compute Engine, FCM, Gemini      | `google-cloud-compute-v1`, else generated                       |
|  [05]   | Kubernetes OpenAPI       | K3s, any cluster                 | `kube` over `k8s-openapi`                                       |
|  [06]   | Official Rust SDK        | Resend, Fastly, WorkOS           | `resend-rs`, `rustls-tls`, defaults off, `fastly-api`, `workos` |
|  [07]   | Swagger 2.0, ARM         | Azure                            | Generated over the bundled spec, `azure_identity`               |
|  [08]   | OpenAPI 3.x              | Listed below the table           | Generated client package per vendor                             |
|  [09]   | Per-page OpenAPI         | Doppler, Backblaze B2 native API | Generated over the document assembled from its pages            |
|  [10]   | No published description | Any vendor so found              | Typed decode of each answer at the boundary                     |

OpenAPI 3.x vendors are DigitalOcean, Cloudflare, Bunny, Tailscale, Neon, Aiven, ClickHouse Cloud, GitHub, Grafana Cloud, Stripe, PagerDuty, OpenAI, OpenRouter, Telnyx, and Mender, and Incus's Swagger 2.0 generates the same way.

HTTP:
- `reqwest` is the one HTTP client of Zirbana's own calls, since Google's, Resend's, and the generated clients use it
- `hyper` stays beneath `bollard`'s Docker transport and `tonic`
- `hyper`'s `client::conn::http1` serves HTTP over a stream the engine opened (an SSH channel to a probe), which `reqwest` cannot take
- Generated clients hold no retries, pagination, or waits, which each kind's lifecycle supplies

### [03.2]-[GENERATION]

Generation runs by `cargo xtask write` and again by `cargo xtask check`, which fails a generated file that differs:
1. Pins: each vendor's spec source, a repository commit or a URL with the SHA-256 of the bytes read, Stripe's being `latest/openapi.spec3.json`, which holds its v1 and v2 paths
2. Corrections: RFC 6902 patch files beside the pin, applied by `json-patch`, each opening with `test` operations so a moved spec fails by name
3. Patches: DigitalOcean's integer ids take `format: int64` in place of `i32`, and Cloudflare's `enum: [null]` leaves each selected schema
4. Selection: Redocly CLI `bundle` with `filter-in` over the matrix's operation IDs and `--remove-unused-components`, the one selection
5. Bundling: the same `bundle` inlines ARM's cross-file `$ref`s into one reference-closed document
6. Generation: one OpenAPI Generator `batch` in one JVM, `rust` target, `library=reqwest`, `supportMultipleResponses=true`, `useChrono=false`
7. Answers: Zirbana's `api.mustache` keeps the status and headers and decodes the body by status code, where the stock one fails a bodiless 202
8. Forms: its form branch encodes each property by the body's `encoding` (`deepObject`, `explode`), as Stripe reads `enabled_events[]`
9. Manifests: `Cargo.mustache` writes workspace rows, `publish = false`, no `license`, and no `[features]`, the workspace's `reqwest` row choosing TLS
10. Output: one private package `zirbana-<vendor>-client` per vendor at `crates/clients/<vendor>`, formatted by `rustfmt` as written

Generation reads the matrix and pinned inputs alone, so a clean checkout regenerates every client without compiling one, and regenerate-and-compare runs in the gate, byte-identical on a Mac and on Linux.

Generated packages keep the `rust` target's own `src/` layout and take no `[lints] workspace = true`, since the workspace denies every group and generated module names fail `non_snake_case`; `cargo clippy` and `cargo doc` build them, and Rasm's lint library holds hand-written code alone.

### [03.3]-[MATRIX]

Capability matrix `crates/integrations/vendors/matrix.toml` scopes every vendor kind:
- Rows are resource kinds, bootstrap inputs, and runtime calls of vendors' clients, derived by walking the ten companies through every category
- `digitalocean.server` needs a Droplet, an SSH key, a firewall, a volume, and a reserved IP, and `aiven.cache()` an Aiven service
- Each row states kind, vendor, requests and companies reaching it, operation IDs, lifecycle source, identity, and ownership mark
- Each row states idempotency scope and retention, recoverable identifiers, and secret-return rule
- Each row states recovery after an ambiguous create, and its case against the vendor
- `xtask` decodes it with `serde` into typed rows for selection
- `vendors` decodes the same file, keying provisioned rows by `plan::ResourceKind`, refusing a row naming no vendor kind and a vendor kind with no row
- Docker, supervisor, share, and cluster kinds take no row
- Kinds count as built once their case against the vendor passes, and an enum variant proves no coverage
- Vendor-wide ratings form no row

### [03.4]-[LIFECYCLE]

Lifecycle decoded from vendor metadata by `xtask`, written as typed tables `vendors` reads:

| [INDEX] | [VENDOR]     | [METADATA]                                                                              | [READ_BY]                    |
| :-----: | :----------- | :-------------------------------------------------------------------------------------- | :--------------------------- |
|  [01]   | AWS          | Registry schema: identifiers, create-, read-, write-only fields, `handlers`, `tagging`  | `serde` decode of the schema |
|  [02]   | Google Cloud | `google.api.field_behavior`, `google.api.resource`, `google.longrunning.operation_info` | `protoc`, `prost-reflect`    |
|  [03]   | Azure        | `x-ms-mutability`, `readOnly`, `x-ms-secret`, `x-ms-long-running-operation`             | `serde` decode of the spec   |

Lifecycle written as typed Rust per kind, where no metadata states it:
- OpenAPI vendors, whose specs hold no replacement rules, and Compute Engine and other Discovery APIs
- Polling of DigitalOcean actions, and convergence lag (a read lagging a finished change)
- Action chains (IPv6 enabled as an action, disabled as a replacement), and delete-before-create orders
- Retries honoring `Retry-After`, and readiness

Kubernetes lifecycle is `kubernetes`'s own, never a generated table: field managers, dry-run, `resourceVersion` and UID preconditions, and no forced ownership unless a plan states it.

No cross-vendor lifecycle language and no Terraform-generation extension enters.

### [03.5]-[BOUNDARIES]

One client per vendor serves every boundary:

| [INDEX] | [BOUNDARY]       | [HOLDS]                                                                                 | [RUNS_IN]                   |
| :-----: | :--------------- | :-------------------------------------------------------------------------------------- | :-------------------------- |
|  [01]   | Provisioned      | Machines, DNS records, buckets, tunnels, tailnet keys, secret projects, mail domains    | Operation graph, journaled  |
|  [02]   | Engine bootstrap | State bucket before any state, account and token check, secret store read before a plan | `deployment`, outside units |
|  [03]   | Runtime delivery | Mail, push, vendor events verified, deduplicated, replayed, webhooks out                | `relay`                     |

Bootstrap holds no exemption:
- Account and credential prerequisites are stated
- State bucket's creation takes a stable identity, recovered by the vendor's documented operation
- Its record enters state once state exists
- Vendor credentials are read from the secret store, one typed variable name per credential, the one its vendor's client reads

## [04]-[PROGRAMS]

Rust is the engine's language, and some things exist only as programs in another. Each runs as its own program, never linked into the engine and never rewritten:

| [INDEX] | [PROGRAM]         | [WRITTEN_IN] | [DOES]                                   | [RUN_BY]  | [SPEAKS]                 |
| :-----: | :---------------- | :----------- | :--------------------------------------- | :-------- | :----------------------- |
|  [01]   | `limactl`         | Go           | Linux guest that runs Docker on a Mac    | `docker`  | Arguments and exit codes |
|  [02]   | OpenAPI Generator | Java         | Client package per spec-generated vendor | `xtask`   | Spec in, Rust source out |
|  [03]   | Redocly CLI       | JavaScript   | Selected, pruned, bundled spec           | `xtask`   | Spec in, spec out        |
|  [04]   | `protoc`          | C++          | Descriptor set of Google's protos        | `xtask`   | Protos in, descriptors   |
|  [05]   | `mender-artifact` | Go           | Mender artifact signed under a key       | `vendors` | Arguments and exit codes |

Process boundaries and fetching:
- Linking Go or C++ into a Rust binary through a C header works, at the cost of one runtime inside another and a harder build per platform
- Each program's owner fetches it on first need at a pinned version with its SHA-256 checked over `reqwest`, into the engine's own folder
- `docker` fetches `limactl` and Docker's install script, and `machine` the Linux engine it copies to a machine
- Fetches use no tool manager of a consumer
- Lima alone runs the guest from a file the engine writes, with no `docker` client and no Docker context on the Mac
- Generation programs run at `cargo xtask write` and `check` alone, pinned by `.config/mise.toml` and the pnpm workspace
- No helper protocol of Zirbana's own exists

Programs that are no helper:
- Catalog members' tools sit in that member's image: PostgreSQL's structure-diff tool, backup tool, and pooler
- `tailscaled` is part of a machine's baseline, never fetched by the engine
- `image` writes a snapshot through `gix` and runs `git daemon` to serve it, since `gix` has no server side
- Deploying computers hold that program of Git
- `uv` and `dotnet` run in a container of their base to read an app's closure, and no app tool is needed on the deploying computer

## [05]-[DESCRIPTION_AND_PACKAGES]

### [05.1]-[DESCRIPTION]

Every shape a consumer can state is one Rust type, and everything a language sees is generated from those types:

```mermaid
flowchart LR
    types["Types of crate document: serde and schemars derives, roles"] -->|schemars, in process| bind["Description decoded by codegen"]
    bind -->|builder writers of codegen| builders["Builders, committed in each declaring package"]
    types -->|same Schema| editors["zirbana.schema.json, for editors and review"]
    kernel["Kernel per language, written by hand"] --> package["Declaring package"]
    builders --> package
    types -->|same types| engine["Engine reads documents with them"]
    types -->|each decoded app, through the app file writers of codegen| generated["File each app reads, never committed"]
```

Types and their homes:
- `document` holds every shape of the document: names, measures, keep, lifetimes, refusals, secrets, slots, member and vendor options
- `document` holds `Text`, the decoder refusing a NUL in text a shell line takes
- `document` holds `VariableName`, the name a base's `env` holds, and `ContainerVariable`, the name a container's `env` holds
- `document` groups concepts in folders under its root (`members`, `vendors`), a folder per concept of more than one module, each module private
- `document` holds the session's wire types, so `xtask` generates their language types with no edge to `session`
- Each vendor and member owns its option types in its own module of `document`, and each slot is a plain enum of its forms
- `document` holds registry hosts and the variable name `DOCKER_AUTH_CONFIG`, and `image` the credentials it decodes to
- Engine and description cannot disagree: they are the same types

Codecs:
- `serde` is the one codec of every shape Zirbana owns, and `schemars` its one description derive
- `schemars_derive` reads serde's own attributes, so renames, tags, `deny_unknown_fields`, and defaults reach the schema as serde reads them
- Decoding stays strict: `Strict` and `Tagged`, `serde_with`'s `MapPreventDuplicates`, `nutype` checked values, `serde_path_to_error` paths
- Checks report every refusal together through `validated` and `nonempty-collections`
- Canonical RFC 8785 bytes of requests and records come from `serde_jcs` over the same types

Interface description:
- `xtask` builds `SchemaGenerator::default().root_schema_for::<Document>()` in process, and `codegen` decodes that `Schema` into the description
- Decoding reads the wire grammar alone: references, required fields, nullability, scalars, closed records, maps, lists, word sets, tagged unions
- Decoding reads `default` and roles too, and a keyword outside that grammar fails the decode by name
- No Rust representation is inferred from a schema shape
- Defaults reach builders as the values `schemars` writes from `#[serde(default)]` and container defaults
- `schemars` writes a `default` only for a field whose type implements `Serialize` and whose `skip_serializing_if` misses the default
- Every defaulted shape of `document` derives `Serialize`, and no defaulted field skips its own default
- `Role` is one typed enum in `document`, attached by `#[schemars(transform = ...)]` at its field or variant, written as `x-zirbana`
- Roles are `Builder` on a variant and `Positional(n)` on each positional field
- Other roles are `Identity`, `Kind`, `Keys`, `Key`, `Attach`, `Reference`, and `EngineVersion`
- Tagged variants hold their `Builder` role, so decoding never reads a variant from a one-key object or a `const`
- Links name their target type by `JsonSchema::schema_name()`, so no role holds a type name as text
- Key links name the keyed map they draw from by a variant of one `KeySet` enum (`Needs`, `Settings`), so no role holds a field name as text
- Map fields hold `Keys(KeySet::Needs)`, and each field drawing from one holds `Key(KeySet::Needs)`
- Builder modules (`zirbana/digitalocean`) are a typed value of the `Builder` role, `Module::Root` or `Module::Vendor(Vendor)`
- `module_path!()` in a variant's attribute names its enum's module, never the vendor's, and a serde tag is text
- Validation checks cross-shape rules alone: duplicate positions, links with no target, key sets with no map, spellings languages collide on
- One decode yields every language's spelling as overlay data, each writer reads that one description, and it is an `insta` snapshot
- Shapes with no builder of their own are exported by the first module
- `codegen` reads a member's outputs from `document`'s `Property`, and the description holds no outputs
- Vendor modules `zirbana/<vendor>` are a vendor object in TypeScript, a module the root re-exports in Python, and a static class in C#
- Roles hold what a data-shape schema has no place for, as Pulumi's package schema and Dagger's are purpose-built descriptions
- `zirbana.schema.json` at the repository root is that same `Schema` written for editors and review, and no generator reads it
- `uv.schema.json` and `ruff.schema.json` sit at their roots the same way
- `cargo xtask write` writes it, `cargo xtask check` fails it stale, and a change to it is a visible change in review

Declaring packages and app files:
- Declaring packages hold a kernel written by hand and builders generated from the description
- Kernels hold the value and reference model, writing the document, starting the engine, the fixture client, and act calls
- Generated builders are committed inside each package's source apart from hand-written files, as Dagger, Biome, and oxc commit theirs
- `.gitattributes` marks every generated file `linguist-generated`, `zirbana.schema.json` among them
- Writers are Zirbana's own over `genco`, since no generator writes the builder form (positional, options, attach, keyed values)
- Builders accept one language-neutral list of forms per field, with no overloads multiplying across fields
- App file writers cover TypeScript, Python, C#, and Rust, each taking one decoded app of `document`, whose `given` yields each key's record
- `codegen` resolves a TypeScript project's configuration itself (`extends`, specifiers, `exports`) over `jsonc-parser`
- Zirbana's file-placement rule reads that resolution, and every refusal names its faulty part
- No build of an app runs the definition

Every language declares alike:
- Every document holds a schema version field, and no engine meets a document it cannot date
- Fixtures, definition to document, are the test contract of every language
- No function or generic trick carries meaning in a document, and no shape is one only TypeScript can state

### [05.2]-[DEFINITION]

Definitions run with no host for any language inside the engine:

| [INDEX] | [LANGUAGE] | [CONSUMER_RUNS]                       |
| :-----: | :--------- | :------------------------------------ |
|  [01]   | TypeScript | `npx zirbana plan`                    |
|  [02]   | Python     | `uv run zirbana plan`                 |
|  [03]   | C#         | `dotnet backend.cs plan`              |
|  [04]   | Rust       | `cargo run --example backend -- plan` |
|  [05]   | Any        | `zirbana logs <name>`                 |

What runs each definition file:

| [INDEX] | [LANGUAGE] | [WHAT_RUNS_THE_FILE]                                                                            |
| :-----: | :--------- | :---------------------------------------------------------------------------------------------- |
|  [01]   | TypeScript | Node on `PATH`, started by the engine with runner `zirbana/definition` on `backend.ts`          |
|  [02]   | Python     | `python3` on `PATH`, started by the engine as `python3 -m zirbana.definition backend.py`        |
|  [03]   | C#         | .NET runs `backend.cs` as one file, and `Zirbana` starts the engine it holds                    |
|  [04]   | Rust       | Cargo runs `backend.rs`, the root package's example, and `zirbana` starts the engine it fetched |
|  [05]   | Any        | Same: a command that starts from a definition emits again                                       |

Engine and runtimes:
- Runners write the definition's backend value as `document.json` into a folder `ZIRBANA_OUTDIR` names, and the engine reads it after exit 0
- Engine emits each language's definition by its runner, `dotnet backend.cs` and `cargo run --example backend` among them
- Engine imports the runner `ZIRBANA_RUNNER` names, else `zirbana/definition`, and npm's `bin` launcher names its own copy
- `npx` runs a definition with no `node_modules` above it
- Nothing a definition prints reaches the engine
- Declaring needs no live protocol: a declaration is plain data and passes no handle or callback
- Act calls from a declaring package start the engine with arguments and read JSON back
- Node strips types from a project's own files and refuses files under `node_modules`, and a declaring package publishes JavaScript with types
- Definition files hold erasable syntax alone, a closed set of words being a union passed as text, never an `enum`
- `backend.cs` opens with a `#!` line, since CA2266 warns on a one-file program without one
- `backend.cs` names `Zirbana` and its version by `#:package`, since a one-file program has no project file
- `backend.rs` is an example, since stable Cargo 1.100.1 refuses a one-file package without `-Zscript`
- Examples read `zirbana` as a development dependency and run from a virtual workspace's root
- Rust definitions take each declaration's source site from `#[track_caller]`
- `Zirbana` includes `build/Zirbana.props` with static usings, and a one-file definition compiles with no `using` line

Session process:
- One detached engine process per user, the session process, cleans up fixtures and ephemeral things
- Session process speaks JSON-RPC 2.0, one message per line, on a Unix socket in the engine's folder
- Declaring packages start `zirbana session attach`, an engine child that holds the connection and speaks the same form over its stdio
- Commands `session serve` and `session attach` are that process, held by `session` with its run labels and counts
- Testcontainers' Ryuk and Aspire's detached orchestrator are its precedent

Agents reach the engine's operations as MCP tools `cli` serves, each request answered alone, apart from the session process and its connections.

### [05.3]-[PACKAGES]

Each language has a declaring package and a worker package, named by role:

| [INDEX] | [PACKAGE]             | [NAMED]                                                   | [HOLDS]                               |
| :-----: | :-------------------- | :-------------------------------------------------------- | :------------------------------------ |
|  [01]   | Declaring             | `zirbana` on npm, PyPI, and crates.io, `Zirbana` on NuGet | Declaring, test fixtures, CLI, engine |
|  [02]   | Worker                | `@zirbana/worker`, `zirbana-worker`, `Zirbana.Worker`     | Worker builder, sending, native core  |
|  [03]   | Engine, per platform  | `@zirbana/cli-<platform>`                                 | One engine binary                     |
|  [04]   | Binding, per platform | `@zirbana/worker-<platform>`                              | One native library                    |

Dependents:
- Declaring packages are a dependency of a repository's root, for development
- `zirbana-worker` publishes on PyPI and crates.io, and worker packages are a dependency of an app that receives or sends work
- Platform packages are a dependency of their parent package, and no consumer names one

Engine binaries arrive through each ecosystem's registry:

| [INDEX] | [ECOSYSTEM] | [BINARY_ARRIVES_AS]                                                               | [FOUND_BY]                         |
| :-----: | :---------- | :-------------------------------------------------------------------------------- | :--------------------------------- |
|  [01]   | Node        | Exact-version per-platform `optionalDependencies` with `os` and `cpu` alone       | Resolving the platform package     |
|  [02]   | Python      | One platform wheel, the binary under `<name>.data/scripts/` by `bindings = "bin"` | Scripts path of its environment    |
|  [03]   | .NET        | `runtimes/{rid}/native/` inside `Zirbana`, an ordinary library package            | `AppContext.BaseDirectory`         |
|  [04]   | Rust        | Engine release pinned to the crate's own version, fetched at first use            | Engine folder of the crate's fetch |

Commands and precedents:
- `npx zirbana` runs the `bin` launcher, as SST and Biome publish theirs, and `uv run zirbana` runs the wheel's script, as uv publishes its own
- `dotnet backend.cs plan` runs a definition with no launcher, as `Selenium.WebDriver` and `Temporalio` hold their native files
- Rust's `zirbana` fetches its engine at first use, since crates.io holds no binary and Cargo puts no dependency's binary on `PATH`
- Release writes the platform packages into the published `package.json`, and the repository's manifest holds none

Engine packages:
- Installs by pnpm resolve each optional dependency from the registry, excluding one no registry holds, and no registry holds one before a release
- Apps with no workers add no production dependency, and a C# app's project file then names nothing of the product
- No install script runs: pnpm and Bun refuse them by default
- One package with subpaths would put the engine binary in every production image: optional dependencies install with whatever imports them
- NuGet refuses a tool package as a reference, and `Zirbana` is one library package that holds the engine, as `Selenium.WebDriver` holds its Rust tool
- Engine platforms are macOS arm64, and Linux x64 and arm64, each Linux build a static musl one that runs on any libc
- Both npm and pnpm skip in silence a package stating `libc` of `musl` on a glibc host, and an engine package states no `libc`
- `zirbana` on PyPI publishes platform wheels and no source distribution, since the engine's crates enable nightly feature gates
- Installers on a platform with no wheel answer with their own "no matching distribution"
- `Zirbana` on NuGet holds the engine of every runtime identifier, and a build copies each into its consumer's output
- Packages of npm and PyPI on a Mac hold the Mac binary alone
- For a machine, the deploying computer takes the Linux engine from its installed package where that package holds it, NuGet's
- Elsewhere it fetches the Linux engine its ecosystem publishes (npm's package, PyPI's wheel, Rust's release), checks its hash, and copies it over SSH

Worker packages:
- Worker platform packages are five, in napi-rs spelling: `darwin-arm64`, `linux-x64-gnu`, `linux-arm64-gnu`, `linux-x64-musl`, `linux-arm64-musl`
- Per-platform packages are release output, and no source folder holds them
- `@zirbana/worker` states no `engines`, and the worker wheel is one per platform, built at `abi3t-py315` and tagged `cp315-abi3.abi3t`
- CPython 3.15 and its free-threaded build both load that wheel
- Both Python packages state `requires-python = ">=3.15"`

Names follow role, as Temporal names its packages: `-sdk` names an in-app library on npm, PyPI, and crates.io and a build-time package on NuGet, and `-runtime` a compiler's part. These files say declaring package and worker library.

### [05.4]-[RELEASE]

One version serves every package:
- Cargo workspace version is its source
- Worker's Python package reads it through maturin, and `zirbana` reads `_generated/_version.py`, which `cargo xtask write` writes, so its tests build no binary
- `cargo xtask write` writes it into `Directory.Build.props` for .NET, and `cargo xtask check` refuses each other manifest whose version differs
- Per-platform packages and engine releases publish before the packages that name them
- Release is one GitHub Actions workflow written by hand, its per-platform packaging a matrix job, and no release tool's configuration exists
- Release starts on a `v<version>` tag of a commit on `main` whose gate passed, and builds each engine platform on a hosted runner of that platform
- Engine release holds each platform's engine as `zirbana-<os>-<cpu>` beside `SHA256SUMS`
- Registries npm, PyPI, and NuGet take the publishing job's OIDC token through a trusted publisher
- GHCR takes the job's `GITHUB_TOKEN`, and Docker Hub a token of the repository's secrets
- Member image builds in its own workflow when its Dockerfile or pin changes, each platform on a native runner, one index in GHCR and Docker Hub
- Pins `cargo xtask bump` reads back from both registries reach `main` by pull request once the engine's own solve reproduces them on each platform
- Engine's workflow generator serves consumers' backends alone, never this repository's release
- `zirbana-worker` and `zirbana` publish to crates.io under the MIT license of `LICENSE`
- `[workspace.package]` states that license once a published member inherits it, since Cargo's lints refuse a workspace field no member inherits
- Every other crate states `publish = false`

## [06]-[WORKER_LIBRARY]

Code inside an app cannot be a declaration, and it has a library of its own. Its core is Rust, bound into each language as a native library, as Temporal binds one core under each of its SDKs:

| [INDEX] | [LAYER]         | [WRITTEN]                        | [HOLDS]                                                                             |
| :-----: | :-------------- | :------------------------------- | :---------------------------------------------------------------------------------- |
|  [01]   | Core            | Once, in crate `worker`          | Poll and complete on serialized messages, leases, acknowledgment, stores, decisions |
|  [02]   | Rust API        | Once, in crate `worker`          | Typed queues, closures, and concurrency for a Rust program, over the core           |
|  [03]   | C interface     | Once, in crate `worker-c`        | Core for .NET and any other caller of a C interface                                 |
|  [04]   | Binding         | Per language, beside its package | Node-API for Node, PyO3 for Python, and the C interface for .NET                    |
|  [05]   | Idiomatic layer | Per language                     | Builder, dispatch, concurrency primitives, cancellation, sending, trace span        |

Crates and modules:
- Core and Rust API are modules of one crate, `worker`, since no direction of use separates them, where Temporal and Apalis publish them apart
- No `-core` crate exists
- Every binding uses the core's serialized interface alone
- Core does its own I/O, as Temporal's does
- Decisions form one machine with no I/O, clock, or runtime: events in, commands out, `now` always a value
- Decision events are `Tick`, `Asked`, `Completed` (a binding's completion), `Called` (a handler's call), `Answered`, and `ShutdownAsked`
- Decision commands are `Lease`, `Renew`, `Settle` (a batch of `zirbana.settle`), `Fire`, `Journal`, `Answer`, and `Wait`
- Each worker's task runs each command and feeds its answer back
- Stores are modules of the core: `postgres` over the work schema behind a Cargo feature, and `memory` with none
- `memory` holds the same deliveries, deadlines, and fences as `postgres`
- One C interface crate serves every caller of a C interface, as Temporal's C bridge does
- Node and Python binding crates sit beside their language packages, each folder holding a `Cargo.toml` and that language's manifest
- Binding folders keep Rust in `src` and the language's source in a sibling folder, as oxc, Turso, Temporal, and Polars keep theirs
- `worker` uses no engine crate: a program with no backend uses workers alone
- Engine uses `worker` one way, `shares` running its installer
- Layers [04] and [05] are all a new language costs

Leases and stores:
- One lease identity `Lease { id, delivery, attempt }` names each delivery, and a cancel names its delivery
- Fenced mutations require a non-null delivery token and an unexpired deadline, stated as schema invariants
- Renewals and completions are batched into conditional set-based statements over `unnest` with `FOR UPDATE SKIP LOCKED`
- Batched statements take a bounded `SET LOCAL lock_timeout` and return `Applied`, `Busy`, `Lost`, or `Cancelled` per delivery
- Open `zirbana.step` transactions of a handler stall no other lease, and one lapsed lease rolls back no sibling, as River's completer does
- Renewals take priority over other store calls when their deadline nears
- Polls reserve capacity before leasing, counting requests, buffered deliveries, and active handlers, as Temporal's poll buffer does
- Store-authoritative lease expiry covers running and buffered deliveries, and later context calls on a lost delivery fail
- SQLSTATE decodes once into a typed code, `ZW001` to `ZW005` and the transient classes as variants
- Migrations are SQLx `migrate!` scripts under one worker-owned installer on a direct connection, never through transaction-mode PgBouncer
- Workers accept every schema at or past their minimum that serves their core, checked again at reconnect, so they run through an additive migration

Binding contract is defined once, as serialized messages, each one JSON value:

| [INDEX] | [MESSAGE]                    | [HOLDS]                                                                                                  |
| :-----: | :--------------------------- | :------------------------------------------------------------------------------------------------------- |
|  [01]   | Open                         | `source` of its kind, `timeout` as stated text, `retry` as `{ attempts, cap }`, `partition`, `version`   |
|  [02]   | Poll                         | `{ "slots": <u16> }`, zero still receiving cancellation and shutdown                                     |
|  [03]   | Work, Cancel, Shutdown       | Envelope and its `Lease`, a cancel naming its `Lease` and reason (`Lost` among them), or the last answer |
|  [04]   | Complete                     | Id, delivery, and completed, retry after a delay, failed, or diverged                                    |
|  [05]   | Send                         | Payload, dedup key, delay, partition, priority, and headers its language's layer fills                   |
|  [06]   | Stop                         | `{ "grace": <text> }`, asking for shutdown                                                               |
|  [07]   | Step, Sleep, Wait, Emit, Key | Calls of a running handler, each answered                                                                |
|  [08]   | Patched, Spawn, Join         | Calls of a running handler over its journal and child runs, each answered                                |

Message types:
- Messages derive `serde` with `Box<RawValue>` payloads and `MapPreventDuplicates` headers
- Messages derive `JsonSchema` behind the optional dependency's own `schemars` feature, which `xtask` turns on
- `codegen` generates every language's message types from that description

Where each concern runs:
- Cancellation and shutdown reach a language through the poll a binding keeps open, a poll at zero capacity among them
- Dropped polls close their receiver, then take any pending message
- Core's task per worker renews and cancels whether or not a binding polls
- Dispatch, concurrency primitives, and cancellation belong to each language, and `timeout` is cooperative
- Bindings suspend and cancel through each language's structured cancellation, so handlers unwind and release resources
- Envelopes hold `traceparent` in their headers, and each language's layer opens the span through its own OpenTelemetry API
- Core exports no spans, since a span the core exported could not parent a handler's own
- `send` goes through the core, and with the default store it is one public SQL function too
- Transactional sends and checkpoints are one SQL function contract run on the application's own connection and transaction
- Engine installs a queue's SQL in a backend through the worker's installer, and the library's `install` call does so with no backend
- One tokio runtime serves one process
- Each language's `run` listens for `TERM` and `INT` and asks the core to shut down, the Rust API's in module `run` of `worker` among them
- Core a binding calls installs no signal handler

Runtimes the core reaches, each a target:

| [INDEX] | [RUNTIME] | [ROUTE]        |
| :-----: | :-------- | :------------- |
|  [01]   | Node, Bun | Node-API       |
|  [02]   | Python    | PyO3           |
|  [03]   | .NET      | C interface    |
|  [04]   | Rust      | `worker` crate |

Worker library serves self-hosted backends and workers of any program, and runs no worker as a vendor's function.

## [07]-[REPOSITORY]

One repository, `github.com/bsamiee/zirbana`, private under the MIT license of its `LICENSE`, holds one Cargo workspace at one version for the engine, the declaring packages, and the worker library. No workspace tool (Nx, Turbo, Bazel) sits above Cargo: each language's own tool builds its packages. Every name is an ordinary one that named Rust projects use.

### [07.1]-[TREE]

```text
zirbana
├── crates
│   ├── interface
│   │   ├── document         # names, measures, keep, lifetimes, refusals, secrets, slots, member and vendor options, registry hosts, host words, session wire types, decode, checks, roles
│   │   ├── codegen          # description decode, builder, app file, and CI workflow writers; pure
│   │   ├── session          # fixture session process, run-label reaping
│   │   └── cli              # binary zirbana: arguments, commands, MCP tools, exit codes
│   ├── reconciliation
│   │   ├── plan             # resolution, placement, connection values, engine folder layout, ResourceKind, Address, operations, causes, values, basis; pure
│   │   ├── state            # manifest, journal, checkpoints, locks, records, sealing, file and bucket forms
│   │   ├── shares           # share procedures inside PostgreSQL, Valkey, SeaweedFS, ClickHouse, Traefik, the work schema's install, the instance manager
│   │   └── deployment       # observation, plan assembly, walk, journal writes, recovery, bootstrap, app file writes, housekeeping
│   ├── containers
│   │   ├── docker           # endpoints (socket, Lima guest, dial-stdio), Docker's install, objects, files in containers, labels and hash, gate, port draws
│   │   ├── image            # Git snapshot, build closures and recipes to LLB, BuildKit solve, registry credentials, reads, and pushes, image archives for a cluster
│   │   └── kubernetes       # K3s baseline, workloads by server-side apply, port forwards
│   ├── hosts
│   │   ├── ssh              # russh client, exec, staged writes, forwards
│   │   ├── machine          # baseline facts and converge, register of written files, Linux engine copy, tailnet join
│   │   └── supervisor       # launchd property lists, systemd units, reads, acts, the housekeeping timer, log trims
│   ├── integrations
│   │   ├── vendors          # lifecycle per vendor kind, matrix.toml, generated lifecycle tables, binary bump
│   │   ├── relay            # runtime delivery, run as zirbana relay
│   │   └── gateway          # API key checks and limits, inference gateway, run as zirbana gateway
│   ├── clients
│   │   └── <vendor>         # zirbana-<vendor>-client: generated, private, one per spec-generated vendor
│   └── background-work
│       ├── worker           # core, stores, decisions, migrations, installer, Rust API; published
│       └── worker-c         # C interface over worker
├── packages
│   ├── javascript           # zirbana, worker (Node-API binding crate inside: Cargo.toml, src, src-js)
│   ├── python               # zirbana, worker (PyO3 binding crate inside: Cargo.toml, src, python)
│   ├── dotnet               # Zirbana, Zirbana.Worker
│   └── rust                 # zirbana: Rust declaring package and fixture client; published
├── tests
│   ├── support
│   │   ├── testing          # zirbana-testing: stable, engine-free: case homes, run labels, waits, prerequisites, one error type
│   │   └── engine           # zirbana-testing-engine: engine binary by Cargo's artifact edge, one Docker reach, one Lima stand-in
│   ├── fixtures             # definitions/<case>: a definition per language beside its document.json
│   └── <category>/<crate>   # zirbana-<crate>-tests, mirroring crates/
├── xtask                    # write, check, bump: description, generated source, clients, versions, pins
├── docs
├── .github/workflows        # gate, release, and member image, written by hand
├── zirbana.schema.json      # generated, committed, checked
├── Cargo.toml  Cargo.lock  rust-toolchain.toml  rustfmt.toml  clippy.toml
├── .cargo                   # config.toml, deny.toml
├── .config                  # nextest.toml, hk.pkl, and mise.toml: runtimes, tools, and tasks
├── .vscode/settings.json  .gitattributes  LICENSE  README.md
├── package.json  pnpm-workspace.yaml  pnpm-lock.yaml
└── pyproject.toml  uv.lock
```

### [07.2]-[CRATES]

Rust members sit at `crates/<category>/<crate>`, each concept whole in one crate on one side of a compiler-held boundary:

| [INDEX] | [CRATE]            | [HOLDS]                                                                    |
| :-----: | :----------------- | :------------------------------------------------------------------------- |
|  [01]   | `document`         | Every shape of the document, session wire types, decode, checks, roles     |
|  [02]   | `codegen`          | Description decode, builder, app file, and CI workflow writers             |
|  [03]   | `session`          | Fixture session process, run-label reaping                                 |
|  [04]   | `cli`              | Package `zirbana-cli`, binary `zirbana`, MCP tools                         |
|  [05]   | `plan`             | Resolution, placement, connection values, operations, causes, basis        |
|  [06]   | `state`            | Manifest, journal, checkpoints, locks, records, file and bucket form       |
|  [07]   | `shares`           | Share procedures inside running parts, work schema install, failover       |
|  [08]   | `deployment`       | Observation, plan assembly, walk, recovery, bootstrap, app file writes     |
|  [09]   | `docker`           | Endpoints, Docker's install, objects, files in containers, labels, gate    |
|  [10]   | `image`            | Snapshot, closures, LLB, BuildKit solve, registry, cluster image archives  |
|  [11]   | `kubernetes`       | K3s baseline, workloads, port forwards                                     |
|  [12]   | `ssh`              | `russh` client, exec, staged writes, forwards                              |
|  [13]   | `machine`          | Baseline, register of written files, Linux engine copy, tailnet            |
|  [14]   | `supervisor`       | Property lists of launchd, units of systemd, housekeeping timer            |
|  [15]   | `vendors`          | Lifecycle per vendor kind, matrix, lifecycle tables, binary `bump`         |
|  [16]   | `relay`            | Runtime delivery, run as `zirbana relay`                                   |
|  [17]   | `gateway`          | API key checks and limits, inference gateway, run as `zirbana gateway`     |
|  [18]   | `clients/<vendor>` | Generated client of one vendor, package `zirbana-<vendor>-client`, private |
|  [19]   | `worker`           | Core, stores, decisions, migrations, installer, Rust API                   |
|  [20]   | `worker-c`         | C interface                                                                |

Categories:
- `interface` holds the planes consumers meet: Declare (`document`, `codegen`), Act (`cli`), Test (`session`)
- `reconciliation` holds desired state reconciled against observed
- `containers` holds what builds and runs OCI containers, `hosts` the computers the engine reaches, and `clients` the generated API clients
- `integrations` and `background-work` take their area's name

Names:
- Crate folders drop the product's prefix and packages keep it (`crates/reconciliation/plan` is `zirbana-plan`)
- Children omit their parent's word, as `clients/stripe` holds `zirbana-stripe-client`
- `zirbana-cli` is private with `[[bin]] name = "zirbana"`, since the published Rust declaring package owns `zirbana` on crates.io
- `ResourceKind` and `StateUnit` take their qualifier, since `Kind` names `document`'s identity kinds and `Unit` a systemd unit
- `packages` is the ordinary folder for language packages, and `javascript` its folder for Node

Members and vendors inside `document`:
- Members are one module of `members` until a second form, then a folder with one module per form named by the value that selects it
- Form modules are `machine`, `cluster`, or a vendor's name
- `Postgres`, a request's options, and `Structure` sit in the member's module, and `Request::Postgres` names that type
- Products filling more than one category keep what their members share (pin, image) in one module, as `valkey` serves `cache` and `key_value`
- Vector keeps `kafka.rs` beside `sources/kafka` and `sinks/kafka` the same way
- Categories are values of `Category`, `queue` and `stream` among them, and no module stands for one
- Each base (`node`, `python`, `dotnet`, `rust`, `files`) owns its option types in `bases`, and `image` holds each base's build recipe
- SeaweedFS's module states `REGION`, the region each SeaweedFS call is signed in and an app's variable holds
- Each member's pin is a typed constant of its module, read at compile time, and each member image's Dockerfile sits beside its module
- Vendor option types sit in one module of `vendors` per vendor, each with a Rust name like `cloudflare::Zone` and a schema name like `CloudflareZone`
- Schema names join vendor and type through `#[schemars(rename)]`, since schemars numbers a repeated name and `module_name_repetitions` refuses `cloudflare::CloudflareZone`

### [07.3]-[DIRECTIONS]

Crates use crates as drawn, every direct edge shown, and a crate boundary exists where a direction must hold:

```mermaid
flowchart BT
    document["document"]
    codegen["codegen"] --> document
    plan["plan"] --> document
    state["state"] --> plan
    state --> document
    ssh["ssh"] --> document
    docker["docker"] --> plan
    docker --> document
    docker --> ssh
    image["image"] --> plan
    image --> document
    image --> ssh
    image --> docker
    kubernetes["kubernetes"] --> plan
    kubernetes --> document
    kubernetes --> ssh
    machine["machine"] --> plan
    machine --> document
    machine --> ssh
    machine --> docker
    supervisor["supervisor"] --> plan
    supervisor --> document
    supervisor --> ssh
    shares["shares"] --> plan
    shares --> document
    shares --> worker["worker"]
    vendors["vendors"] --> plan
    vendors --> document
    vendors --> clients["clients packages"]
    relay["relay"] --> document
    relay --> worker
    relay --> clients
    gateway["gateway"] --> document
    gateway --> worker
    gateway --> clients
    deployment["deployment"] --> document
    deployment --> plan
    deployment --> state
    deployment --> codegen
    deployment --> ssh
    deployment --> docker
    deployment --> image
    deployment --> kubernetes
    deployment --> machine
    deployment --> supervisor
    deployment --> shares
    deployment --> vendors
    session["session"] --> deployment
    session --> document
    session --> plan
    session --> docker
    cli["zirbana-cli, the binary"] --> session
    cli --> document
    cli --> plan
    cli --> supervisor
    cli --> shares
    cli --> deployment
    cli --> codegen
    cli --> relay
    cli --> gateway
    xtask["xtask"] --> document
    xtask --> codegen
    xtask --> worker
    c["worker-c"] --> worker
    node["Node-API binding"] --> worker
    python["PyO3 binding"] --> worker
```

Edges:
- `document` names no member, and `codegen` and `plan` read `document` alone
- `state` reads `plan` and `document`, and `ssh` reads `document`
- System crates (`docker`, `image`, `kubernetes`, `machine`, `supervisor`, `shares`, `vendors`) read `plan` and `document`
- `docker`, `image`, `kubernetes`, `machine`, and `supervisor` read `ssh`, and `image` and `machine` read `docker`
- `shares` reads `worker` for the work schema's installer, and `vendors` reads the `clients` packages
- `relay` and `gateway` read `document`, `worker`, and the `clients` packages, `cli` alone reads them, and `deployment` renders their daemons with no edge to either
- `deployment` reads `document`, `plan`, `state`, `codegen`, `ssh`, and every system crate
- `session` reads `deployment`, `document`, `plan`, and `docker` for run-label reaping, and `cli` reads `session`, `deployment`, `codegen`, `document`, `plan`, `relay`, and `gateway`, and stays a thin entry
- `cli` reads `supervisor` for `zirbana probe`, a daemon's readiness check, and `shares` for `zirbana instance-manager`
- `worker` reads no engine crate, and `worker-c` and the binding crates read `worker`
- `xtask` reads `document`, `codegen`, and `worker` with its `schemars` feature, and no crate names `xtask`
- `xtask` decodes `matrix.toml` and the pins itself, and `cargo xtask bump` runs `vendors`' binary `bump`, so `xtask` names no generated client
- `zirbana-testing` reads no engine crate, and `zirbana-testing-engine` reads it, `document`, `plan`, `ssh`, `docker`, and the engine binary through Cargo's artifact edge
- `zirbana` of `packages/rust` names no engine crate and reaches the engine as a binary, building on stable Rust as a consumer's app does

Pure crates `document`, `codegen`, and `plan` reach no I/O client, and `cargo xtask check` fails a resolved closure of theirs that reaches one, since `deny.toml` wrappers check direct edges alone.

### [07.4]-[TESTS]

Suites sit under `tests/` mirroring `crates/`, one per tested crate, each on the native test harness with `rstest`, `proptest`, `insta`, and `tokio::test`, and no package holds tests apart:
- `tests/<category>/<crate>/` holds `Cargo.toml` (package `zirbana-<crate>-tests`), `main.rs`, case modules by subject, and `snapshots/`
- Each suite's one target is `[[test]] name = "<crate>" path = "main.rs"`
- Suites exist only for crates holding real cases, and a case stays where it fails for a fault a person could make and no other case fails for it
- Support splits by toolchain, since Cargo's artifact edge builds the nightly engine under whatever `rustc` runs
- `zirbana-testing` builds on stable and reads no engine crate, so the worker suite builds on stable
- `zirbana-testing-engine` holds the engine binary, one Docker reach, one Lima stand-in, the remote machine fixture, and the decode helpers
- Databases per case come from SQLx's test facilities, and installation cases run the worker's own installer
- Cleanup runs apart from the feature under test, and a serialization constraint goes only after its shared resource does
- One independently written case list runs over `memory()` and PostgreSQL, with PostgreSQL-only cases for transactions, recovery, migration

Need modules:
- Cases needing a system outside the process and the computer's own tools sit in a module named for it, the innermost above the case
- Need modules are `docker` (a daemon, a container, a `dind`, K3s in Docker), `lima`, `remote` (a tailnet machine), and `account` (vendor credentials)
- `inside` holds cases an outer case runs in a guest or container it made, by the suite binary built for musl Linux, and no profile selects it
- Cases needing more than one system sit under the one fewer computers hold: `remote` and `account` over `docker`, `lima` over `docker`
- Cases needing nothing, local tools, launchd, or a public registry sit in their subject module, since every runner holds them
- `#[cfg]` sits on `mod` lines alone, and no case takes `#[ignore]`
- Platform cases sit in a `macos` module beneath their subject, and `lima` modules take `#[cfg(target_os = "macos")]`, `inside` ones `linux`
- Worker's PostgreSQL cases sit in `postgres::docker`, the `mod postgres` line taking `#[cfg(feature = "postgres")]`
- Cases check their prerequisites at start, and a missing tool, daemon, guest, machine, or credential fails the selected case
- Disposable services start once per run through nextest setup scripts for the `docker` modules reading them, addresses in `NEXTEST_ENV`

Profiles of `.config/nextest.toml`, each inheriting every key of `default` but its filter:

| [INDEX] | [PROFILE]    | [SELECTS]                                                    |
| :-----: | :----------- | :----------------------------------------------------------- |
|  [01]   | `default`    | Every case outside `remote`, `account`, and `inside` modules |
|  [02]   | `hosted-mac` | Every `default` case outside `docker` and `lima` modules     |
|  [03]   | `remote`     | Cases of `remote` modules                                    |
|  [04]   | `account`    | Cases of `account` modules                                   |

Where each profile runs:

| [INDEX] | [PROFILE]    | [RUNS_ON]                                                                |
| :-----: | :----------- | :----------------------------------------------------------------------- |
|  [01]   | `default`    | `mise run gate` on this Mac and on the Linux x64 runner                  |
|  [02]   | `hosted-mac` | Hosted macOS arm64 runner, its image holding no Docker and no Lima       |
|  [03]   | `remote`     | By hand on a computer reaching the machine `ZIRBANA_TRIAL_MACHINE` names |
|  [04]   | `account`    | By hand with the vendor credentials its cases read                       |

Conformance and snapshots:
- `tests/fixtures/definitions/<case>/` holds a definition per language beside one reviewed `document.json`
- `codegen`'s suite runs `zirbana emit` over each case in all four languages through `insta::glob!`, reporting every failing case
- Conformance needs node, uv, the .NET SDK, and Cargo, which `mise install` and the toolchain set, and a missing runtime fails the case
- Generated app files are snapshots, compiled by their language's compiler in the same suite
- Need modules hold no snapshot, so `cargo insta test --check --unreferenced reject` under each runner's profile references every snapshot
- `xtask` keeps its own test of generated output

### [07.5]-[TOOLS_AND_TASKS]

Workspace and tasks:
- Root manifest is virtual, with `resolver = "3"`, `[workspace.package]`, and each internal crate in `[workspace.dependencies]`
- `default-members` leaves out each binding crate, and a root `cargo check` needs no Python
- Each hand-written crate holds `Cargo.toml` and `lib.rs` (`main.rs` for `cli`) beside its module files, with no `src/`
- Generated client packages keep the generator's layout, and binding crates keep `src` beside their language's source
- Crate manifests state `[lib] path = "lib.rs"`, `test = false`, `doctest = false`, and `bench = false`
- Manifests group rows by responsibility with dividers (`[PACKAGE]`, `[TARGETS]`, `[DEPENDENCIES]`, `[LINTS]`), and the root catalog never by vendor
- `rust-toolchain.toml` holds an exact Rust channel, its components, and the release targets
- `.config/mise.toml` holds Node, pnpm, Python, uv, .NET, zig as the C compiler of each musl build, the Cargo tools the gate runs, and hk
- `.config/mise.toml` pins OpenAPI Generator with its JVM and `protoc`, and the pnpm workspace pins Redocly CLI
- Git's hooks run through hk from `.config/hk.pkl`
- Toolchain files pin this repository's own tools, and no consumer meets either
- `cargo xtask write` writes the description, generated source, vendor clients, lifecycle tables, and versions
- `cargo xtask check` fails each one stale or orphaned
- `cargo xtask bump` rewrites each image pin from `regctl`'s reads of each registry the pin names, and `regctl` sits in `.config/mise.toml`
- `cargo xtask bump` runs `vendors`' binary `bump`, which writes each compute vendor's size tables and known names through its generated client
- `mise` tasks drive pnpm, uv, maturin, and dotnet, as Temporal's sdk-dotnet does, and `mise run gate` runs every check as one `depends` graph
- `mise run clean` removes what builds and test runs write, through `cargo clean` and `tsc --build --clean`
- Workflows are GitHub Actions workflows written by hand, one each running the gate, release, and the member image
- Workspaces of pnpm and uv sit at the root beside their lockfiles, as Biome and Rspack keep pnpm's and Turso and pydantic keep uv's
- Both Python packages build with maturin: `bindings = "bin"` for `zirbana`, and `bindings = "pyo3"` for the worker
- Each tool's own lockfile is committed, since this repository builds a binary: `Cargo.lock`, `pnpm-lock.yaml`, and `uv.lock`
- `deny.toml` names which crate may name which, and an edge enters it with the manifest row that makes it

### [07.6]-[RULES]

Rules of the repository's form:

| [INDEX] | [RULE]                                                                              | [PREVENTS]                                  |
| :-----: | :---------------------------------------------------------------------------------- | :------------------------------------------ |
|  [01]   | Crates exist for a direction of use, and modules for everything else                | Dozens of crates with no boundary to defend |
|  [02]   | Module per vendor, base, member, and command, folder per concept                    | Files that grow with every addition         |
|  [03]   | New members and vendors edit their own modules and the closed enums naming them     | Engine code changed for each new part       |
|  [04]   | `document`, `codegen`, and `plan` reach no I/O client, checked over their closure   | Rules testable only against a machine       |
|  [05]   | No worker crate uses an engine crate, and `shares` uses `worker` for its installer  | Workers coupled to infrastructure           |
|  [06]   | No crate or module is named for a grab bag (`utils`, `common`, `helpers`)           | Homes for code with no owner                |
|  [07]   | Declaring packages generate every builder, and only their kernels are hand-written  | Languages that drift apart                  |
|  [08]   | Reconciliation state passes through `state`                                         | Second records with their own lock and key  |
|  [09]   | Crates, folders, and files take a word of the specs or their ecosystem, none coined | Names a newcomer must learn                 |

Conventions inside a crate:
- Modules are `name.rs` with a `name/` folder, and no `mod.rs` exists, as Zed, Materialize, and rust-analyzer keep theirs
- `lib.rs` holds private module declarations, one root `pub use` list, and the crate's one error enum
- `build.rs` exists only for napi-build, and `cargo xtask write` writes the C# of the C interface through csbindgen

## [08]-[TARGETS]

Versions the code is shaped for, where each constrains a piece of the architecture. Runtimes a consumer's app runs on target their newest stable release, every other row the newest release that exists, and nothing is written for an older version:

| [INDEX] | [TARGET]              | [SHAPED_FOR]                      | [CONSTRAINS]                                                             |
| :-----: | :-------------------- | :-------------------------------- | :----------------------------------------------------------------------- |
|  [01]   | Node                  | 26                                | Definition files of erasable syntax, worker binding at Node-API 10       |
|  [02]   | Bun                   | 1.4                               | Worker binding through Node-API                                          |
|  [03]   | Python                | 3.15                              | One `abi3t` worker wheel per platform (PEP 803), `PyModExport` (PEP 793) |
|  [04]   | .NET, C#              | 11, 15                            | `#:package` in `backend.cs`, native files under `runtimes/{rid}/native`  |
|  [05]   | `napi`                | 3.16                              | Per-platform packages by `optionalDependencies`, `os`, `cpu`, `libc`     |
|  [06]   | PyO3, maturin         | 0.30, 1.16                        | `abi3t` feature, and `bindings = "bin"`                                  |
|  [07]   | `schemars`            | 1.2                               | JSON Schema 2020-12, roles by `transform` as `x-zirbana`                 |
|  [08]   | `bollard`             | 0.21.1                            | Engine API 1.53 named on every request, an older daemon refusing it      |
|  [09]   | `kube`, `k8s-openapi` | 5.2, 0.29                         | Feature `v1_37`, server-side apply and its dry-run                       |
|  [10]   | OpenAPI Generator     | 7.28                              | `rust` target, `library=reqwest`, Zirbana's `api.mustache` override      |
|  [11]   | Vendor SDKs           | `aws-sdk-*` 1, `google-cloud-*` 1 | Each SDK's pagination, operations, and retries over `rustls`             |
|  [12]   | Kubernetes, K3s       | 1.37                              | Gateway API alone, no Ingress                                            |
|  [13]   | MCP                   | Revision 2026-07-28               | Stateless: no `initialize`, `server/discover` required, logs to stderr   |
|  [14]   | Mac                   | Newest, Apple silicon             | One Mac engine build, arm64                                              |
|  [15]   | Linux                 | Arm64 and x86-64                  | Units of systemd, the one Linux supervisor form                          |
|  [16]   | Rust                  | Dated nightly                     | Engine crates on `rust-toolchain.toml`'s nightly                         |
|  [17]   | Rust                  | Newest stable                     | `zirbana-worker`, `zirbana`, and `zirbana-testing`                       |

- Row [08] alone lets a dependency bound the newest: the engine names `bollard`'s API version, where newer Docker Engines serve newer ones
- Manifests state the runtime their package is built for (`requires-python = ">=3.15"`, `TargetFramework` of `net11.0`), and that ecosystem's installer reads it
