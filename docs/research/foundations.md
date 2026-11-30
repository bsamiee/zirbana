# [FOUNDATIONS]

Seven foundations of Zirbana's ground-up rebuild, proposed on 2026-11-29, attacked by one Codex and one Antigravity adversary, and decided by an Opus adjudicator on 2026-11-29. Each foundation states its decision, its form exactly, what current code it keeps, rewrites, or deletes, and each risk with the trial that proves it. Findings both adversaries made are applied; disagreements are decided in section [09] with the evidence that decided each. Crate facts were read from crate sources under `~/.cargo/registry/src` and crates.io metadata on 2026-11-29, and 3 probes ran (schemars 1.2.3 output, nextest 0.9.152 setup scripts, insta 1.49.0 `glob!`); a line marked inferred rests on reading, not on a run.

## [01]-[CORE_MODEL]

### [01.1]-[DECISION]

Every change the engine makes, to Docker, a supervisor, a machine, a share inside a part, a cluster, or a vendor, is an operation of one graph: resources with a logical address apart from their physical identity, observed records read each plan, a minimal stored record per resource, a pure diff into ordered operations with a cause each, a walk under a bound per endpoint, and a journal per unit whose manifest accepts each entry.

### [01.2]-[FORM]

Identities:

| [INDEX] | [NAME]                           | [SOURCE]                                   |
| :-----: | :------------------------------- | :----------------------------------------- |
|  [01]   | `Address`                        | OpenTofu `internal/addrs`                  |
|  [02]   | `ResourceKind`                   | Kubernetes `kind`                          |
|  [03]   | `PhysicalId`                     | Compose `ResourceID`, Pulumi `ID`          |
|  [04]   | `OperationId`                    | Compose `PlanNode` ID (`plan.go:123-168`)  |
|  [05]   | `StateUnit`, `Lineage`, `Serial` | OpenTofu `internal/states`                 |
|  [06]   | `Endpoint`                       | DESIGN 17.1, replacing `Reach`, `On`, `At` |

What each identity is:
- `Address` — `{ unit, kind, name }`, logical identity across plan, journal, print, and lock, apart from placement
- `ResourceKind` — Closed unit enum in `plan` of every object kind, vendor kinds included, each served by one system crate
- `PhysicalId` — Native identity a system returned (container ID, Droplet ID, ARN, Kubernetes UID), recorded per address
- `OperationId` — Ordinal newtype of one executable operation inside its plan, `Copy` for `petgraph`'s `DiGraphMap`
- `StateUnit`, `Lineage`, `Serial` — Unit of state, its identity drawn once, and a count raised at each checkpoint
- `Endpoint` — Where an operation runs: this computer, a Lima guest, a machine, a cluster, a vendor account and region

Replacements keep both physical identities of one address until the old one retires, so a crash between create and delete leaves 2 recorded objects, never an unrecorded one.

Operations:
- `Operation { id, address, action, cause, after, scope }`: `after` lists the operations it waits on, `scope` the approved mutation scope (vendor account, project, parent, and native identity)
- `Action` is the one vocabulary of plan, print, and journal, apart from an act a person or agent runs: `Read`, `Create`, `Update`, `Gate`, `Cutover`, `Copy`, `Verify`, `Fence`, `Delete`, `Import`, `Forget`
- `Cause` holds one variant per relation: `Absent`, `Changed { paths }`, `Immutable { paths }`, `Drifted { paths }`, `Moved { from }`, `Restored { to }`, `Unwanted`, `Pending`, `InputReplaced`, `InputUnknown`, `Expired`
- Printing groups operations by address and names a create and a delete of one address a replacement, so no second vocabulary exists

Changes expand into ordered operations:

| [INDEX] | [CHANGE]                 | [OPERATIONS]                                                                               |
| :-----: | :----------------------- | :----------------------------------------------------------------------------------------- |
|  [01]   | New resource             | `Create`, `Gate`                                                                           |
|  [02]   | Changed in place         | `Update`, `Gate`                                                                           |
|  [03]   | Replace, stop first      | `Delete` of the old identity, `Create`, `Gate`                                             |
|  [04]   | Replace, start first     | `Create`, `Gate`, `Cutover`, `Delete` of the old identity                                  |
|  [05]   | Move of stored data      | `Create` target, `Copy`, `Fence` source, `Copy` of the rest, `Verify`, `Cutover`, `Delete` |
|  [06]   | Existing object taken in | `Import`                                                                                   |

Start first or stop first is a fact of each kind's lifecycle: a host port, a one-holder volume, or a name the vendor holds unique forces stop first, and start first holds elsewhere (Uncloud `strategy.go:452-475`). A move verifies the target against the fenced source, so no write lands between `Verify` and `Fence`, and a failed `Verify` stops before `Cutover` with every record still in the source.

Values and records:
- `Value<T>` is `Known(T)` or `Unknown { from: OperationId, path }` at field granularity, so a body with one unknown field still diffs its known fields at plan
- Secret fields hold `secrecy` types, and write-only paths come from each kind's lifecycle facts, so no value carries a sensitivity flag
- Live systems are read each plan: Docker objects, daemons, shares, cluster objects, and vendor resources
- Each address stores a minimal record:
  - Physical identities and ownership claim
  - Last applied managed values in canonical form, each secret value sealed into the unit's credentials
  - Dependencies of the address
  - Creation-only outputs, sealed the same way
- Diff is three-way, over wanted, observed, and last applied values field by field:
  - Field a person changed by hand reads as `Drifted { paths }` beside a `Changed { paths }`
  - Copied label proves no configuration equal (DESIGN 3435-3442)

Stages:
- `plan` resolves the document into the resolved backend, taking the host OS, earlier placements, and machine capacities as values:
  - Resolved backend holds forms, defaults, placement, processes, and the order edges a kind needs
  - Order edges: a volume before its container, a server's gate before its pooler (DESIGN 07.4)
- Each system crate renders its own objects from the resolved backend and reads its endpoint into observed records:
  - Crate judges what it read where the read enters (Docker's error text, `launchctl` output)
- Kubernetes observation reads the live object:
  - Server-side apply dry-run under Zirbana's field manager renders the wanted object as the server would store it
  - Diff then compares like with like and stays pure
- Diff is one pure function per kind, `(wanted, observed, last applied) -> Option<(Change, Cause)>`, each change expanding into its ordered operations of the table above and an unchanged resource into none
- Deletion order comes from the dependencies recorded at the last apply joined with the wanted graph:
  - Removed resource still deletes after its dependents (OpenTofu `transform_destroy_edge.go:225-272`)
- Standalone `plan` mutates nothing
- Endpoints that exist only after an earlier operation (a machine not yet created) are deferred observations, never an absence or a read failure

Plan basis and apply:
- Basis never holds a whole endpoint, and holds:
  - Document digest
  - Engine and description versions
  - Each artifact digest
  - Each read unit's `(lineage, serial)`
  - Each planned address's digest over the fields its diff read
- Apply takes its locks, then checks the basis, then checks each native precondition (ETag, `resourceVersion`, UID, `If-Match`) immediately before the mutation it guards
- Operations whose inputs held `Unknown` render again from committed outcomes before their call:
  - New render fills values or drops work
  - Render adding a resource, a replacement, a destructive action, or a new order fails that operation as inconsistent
  - Failed render asks for a new plan (OpenTofu `node_resource_apply_instance.go:339-350,482-527`)

Walk:
- Graph is `petgraph::graphmap::DiGraphMap<OperationId, ()>`, its cycle check and topological order from `petgraph`, its ready set from in-degree
- Concurrency is a `tokio::sync::Semaphore` per endpoint: the processor count for a Docker endpoint (DESIGN 17.9), one guest operation at a time
- Vendor rates are a `governor` keyed rate limiter per quota scope the vendor states (account, token, endpoint) at its stated rate:
  - Each call takes every scope it falls under
  - Rate is a fact apart from concurrency (Cloudflare limits per account, token, and endpoint)
- Failed operations block their dependents, and independent branches finish and report every failure together
- Removed containers free their name before a create takes it (DESIGN 17.9)

Journal per unit, in the state bucket or file:
- `manifest` is one versioned object holding lineage, serial, holder claims, the accepted chain of entries, and checkpoint, written under `If-Match` of its last version
- Entries are immutable objects `journal/<serial>/<id>`, each id drawn once, written under `If-None-Match` and accepted when a manifest write appends that id to the chain
  - Entries outside the chain (a run stopped between both writes) are read past and removed at the next checkpoint
- `Request { operation, idempotency key, request fingerprint, valid until }` is accepted before its mutation starts, carrying the key the vendor takes:
  - Keys: Cloud Control `ClientToken` valid 36 hours, Stripe `Idempotency-Key`
  - Every call a vendor saw has an accepted `Request`
- `Receipt { operation, receipt }` records an asynchronous operation's handle (Cloud Control `RequestToken`, ARM `Azure-AsyncOperation`, a DigitalOcean action) before polling
- `Outcome { operation, Applied { physical id, record } | Failed { error } | Unresolved }` closes each operation, and a timeout or lost answer is `Unresolved`, never `Failed`
- Checkpoint writes the snapshot, then a manifest raising the serial and carrying every `Request` with no `Applied` or `Failed` outcome into the new chain
  - Entries below that serial are pruned after, and recovery reads the chain of the manifest's serial alone
- Recovery covers every `Request` with no `Applied` or `Failed` outcome, a recorded `Unresolved` among them:
  - Plans a `Read` with cause `Pending`, then recovers by one of:
    - Replay inside the key's validity
    - Polling its receipt
    - Ownership mark
    - Import of a recorded native identity
  - With no evidence left the operation stays `Unresolved`, the run stops naming it, and no operation over its mutation scope starts
- Replacement of an object whose creation-only output was lost happens only through a plan a person approves, never as automatic recovery

Locks and ownership:
- Locks are holder claims with a lease in each unit's manifest:
  - Exclusive claim per mutated unit, and a shared claim per unit a plan only reads, held through the apply
  - Environment apply waits on the app applies reading it, and app applies over one environment run beside each other
  - `account` unit locks only when it changes
- Units a plan only reads are also pinned by `(lineage, serial)` in its basis, so a change between plan and apply fails the basis check
- Holders start no operation once their lease cannot be renewed:
  - New holder waits a full lease past the last renewal, then recovers each outstanding `Request` before any operation over its mutation scope
  - Neither a state write nor an expired lease fences a vendor call
- Logical ownership (the unit owning an address) is apart from physical mutation scope (vendor account, project, parent, native identity)
- Ownership marks go wherever the vendor holds tags, labels, a description, or a record comment (Alchemy's `alchemy:` tag, Docker labels)
  - Plans meeting another backend's mark refuse the object by name, and `adopt` is the command planning an `Import` of it
- Shared native documents (a tailnet policy file, a zone's settings) hold one owned fragment per backend:
  - Fragment is written through the vendor's conditional write (ETag), which keeps every other fragment (DESIGN 2769-2789)
- Untaggable objects need a durable ownership claim, an import of their native identity, or vendor-enforced uniqueness, read at `plan`
  - `check` reads one definition offline and judges no second backend

Placement:
- One requirements model: machines' allocatable memory, CPUs, GPUs, and disk; things' requests; place rows; previous placement records
- Capacity of a vendor machine comes from generated size tables of every compute vendor:
  - `vendors`' `bump` binary writes the tables over each generated client when `cargo xtask bump` runs it, so `xtask` names no client
  - Owned machine's capacity comes from a `Read` its first apply runs before placing anything on it
- Machine placement filters feasible machines, then ranks by DESIGN 14.4's order, Nomad's feasibility then ranking:
  - Order: stay, fewest of that process, fewest things, first by name
- Each placement is recorded at the apply that makes it and read back, so a later machine or release moves nothing running
- Under `'cluster'` the requirements become pod requests, spread constraints, and node selectors:
  - Engine records the node Kubernetes chose
  - Stateful instance keeps its volume's node binding

Vendor resources in the same graph:
- Vendor kinds are `ResourceKind` variants served by `vendors`, endpoint `Vendor { account, region }`, lifecycle of section 02
- Machines a vendor rents (a Droplet) and the containers placed on them form one graph:
  - Machine's address is an input of its baseline operations, which are inputs of its containers, so one plan shows the chain

### [01.3]-[CODE]

- `planner/src/{plan,share,machine,proxy,variables,error}.rs`, `docker.rs` `planned`, `parts` — Rewrite as each system's render and diff
- `planner/src/docker/{registry,deadline,probe}.rs`, `session.rs`, `tend.rs`, `supervisor.rs:390-398`, `supervisor/{launchd,systemd}.rs`, `docker.rs:654-680` — Keep, moved into their system crates
- `executor/src/lib.rs` — Delete; the walk joins `deployment`, stage order becomes edges
- `store/src/bucket.rs` — Rewrite: manifest, journal entries, checkpoints over `aws-sdk-s3`
- `store/src/file.rs` — Keep as the file form of the same manifest
- `store/src/exchange.rs`, `record.rs` port draws — Delete; calls use `reqwest` at their owner, port draws join `docker`
- `resolver/src/{placement,processes}.rs`, `lib.rs` 2 paths — Rewrite as one path in `plan`:
  - `local` an environment of one machine
  - Refusals of a cluster, of more than one machine with no `place`, and of replicas replaced by placement
- `resolver/src/instances.rs` form order, `keep.rs` — Keep, moved into `plan`
- `drivers/src/docker.rs` `changed` — Rewrite: recreate order leaves for the operation graph
- `cli/src/commands/plan.rs:119-120` state check writing the bucket — Rewrite: the capability check moves to bootstrap in `deployment`

### [01.4]-[RISKS]

- One graph bends for a kind (a share's steps, a guest's lifecycle)
  - Trial: Port `local`'s whole plan (guest, engine copy, timer, containers, daemons, shares) and print it
- Re-render at apply widens the approved work
  - Trial: Machine unknown at plan, a container naming it: the container renders again, a new replacement fails it
- Recovery misreads an interrupted create
  - Trial: Kill a run between an entry's write and its acceptance, and between a create and its `Outcome`, rerun: one object, found by key or mark
- Manifest and entries race under one unit
  - Trial: 2 runs on one unit: the second refused at the holder claim, every entry accepted through the manifest
- Lock takeover while the old holder still mutates
  - Trial: Stop a holder's renewals mid-apply: it starts nothing more, and the taker waits a full lease
- Placement moves a stateful part
  - Trial: Add a machine to an environment holding PostgreSQL: nothing moves, a new replica lands by DESIGN 14.4
- Fresh machine planned before it exists
  - Trial: Plan, apply, plan again on a new machine: the first plan defers its reads, the second holds no operation

## [02]-[VENDOR_LAYER]

### [02.1]-[DECISION]

Zirbana integrates each vendor's API itself in Rust: its client from the vendor's official Rust SDK, else a private client package generated from the vendor's pinned spec by openapi-generator over a Redocly-filtered document, else a typed decode at the boundary; each resource kind's lifecycle is decoded from the vendor's own metadata where it publishes some and written as typed Rust where only behavior states it, scoped by a capability matrix of the ten companies.

### [02.2]-[FORM]

Clients by source:

| [INDEX] | [SOURCE]                 | [VENDORS]                                                               |
| :-----: | :----------------------- | :---------------------------------------------------------------------- |
|  [01]   | Smithy                   | AWS                                                                     |
|  [02]   | S3 API                   | State bucket, R2, B2, SeaweedFS, RustFS                                 |
|  [03]   | Protobuf                 | Google Cloud                                                            |
|  [04]   | Discovery                | Compute Engine                                                          |
|  [05]   | Kubernetes OpenAPI       | K3s, any cluster                                                        |
|  [06]   | Official Rust SDK        | Resend                                                                  |
|  [07]   | Swagger 2.0, ARM         | Azure                                                                   |
|  [08]   | OpenAPI 3.x              | DigitalOcean, Cloudflare, Tailscale, Neon, GitHub, Incus, Stripe, Aiven |
|  [09]   | Per-page OpenAPI         | Doppler, Backblaze B2 native API                                        |
|  [10]   | No published description | Any vendor so found                                                     |

Client of each source:
- Smithy — Official `aws-sdk-*`: `aws-sdk-cloudcontrol` where handlers serve, a service SDK otherwise
- S3 API — `aws-sdk-s3` with each endpoint, `aws-sdk-iam` for SeaweedFS's IAM
- Protobuf — Official `google-cloud-*`, their pagination, operations, and retries
- Discovery — Official `google-cloud-compute-v1`, lifecycle in Rust
- Kubernetes OpenAPI — `kube` over `k8s-openapi`
- Official Rust SDK — `resend-rs` (`resend/resend-rust`), `rustls-tls`, defaults off
- Swagger 2.0, ARM — Generated client over the bundled spec, `azure_identity` for tokens
- OpenAPI 3.x — Generated client package per vendor
- Per-page OpenAPI — Generated over the document assembled from the vendor's pages
- No published description — Typed decode of each answer at the boundary

Generation pipeline, run by `cargo xtask write` and repeated by `cargo xtask check`, which fails a generated file that differs, as tried in `vendor-generation-trial.md`:
1. Pins: each vendor's spec source (repository commit, or URL with the SHA-256 of the bytes read), as `google-cloud-rust`'s `librarian.yaml` pins googleapis
   - Stripe pins `openapi.spec3.json`, since Redocly cannot bundle `openapi.spec3.sdk.json`, whose `$ref`s inside `x-stripeProperty` and `x-stripeParam` exhaust it
   - Plain file holds every path the SDK file holds
2. Corrections: RFC 6902 patch files beside the pin, applied by `json-patch`, each opening with `test` operations so a moved spec fails the patch by name:
   - DigitalOcean's integer ids take `format: int64`, which the generator otherwise writes as `i32`
   - Cloudflare's `enum: [null]` leaves each selected schema, which the generator writes as an empty enum
3. Selection: Redocly CLI `bundle` with the `filter-in` decorator over the matrix's operation IDs and `--remove-unused-components`:
   - One `apis` entry per vendor in one `redocly.yaml`, which also inlines ARM's cross-file `$ref`s into one reference-closed document
   - Generator's `FILTER` selects nothing, since the `rust` target writes every operation it marks `x-internal`
4. Generation: one `openapi-generator batch` over every vendor in one JVM, under Zirbana's template directory:
   - Options: `rust` target, `library=reqwest`, `supportMultipleResponses=true`, `useChrono=false` (its `chrono` row fails the bans)
   - `.openapi-generator-ignore` that `xtask` writes drops `README.md`, `git_push.sh`, `.travis.yml`, and `.gitignore`
5. Templates, each change in `api.mustache`:
   - Status and headers stay in `ResponseContent`, and success and error bodies decode by `status.as_u16()`, since the stock template:
     - Drops the status
     - Fails Azure's bodiless 202 create as a decode error
     - Picks a variant by shape through its `#[serde(untagged)]` enum
   - Form branch encodes each property by the request body's `encoding` (`deepObject`, `explode`) through a form encoder, since Stripe reads `enabled_events[]` where `to_string()` writes `a,b`
   - `models::` prefix goes only where a parameter is no form parameter
6. Manifests: `Cargo.mustache` writes `version.workspace`, `edition.workspace`, `publish = false`, each dependency as `{ workspace = true }`, and no `license` and no `[features]`, since the workspace's `reqwest` row chooses TLS and the template's license fails `cargo deny`
7. Output: one private package `zirbana-<vendor>-client` per vendor at `crates/clients/<vendor>`, apart from hand code, since the generated modules name crate-root `apis` and `models` (`api.mustache:2-5`)
8. Formatting: `rustfmt` under the root `rustfmt.toml` formats each written file, so `cargo fmt --check` passes the output unchanged

Generation reads the matrix and pinned inputs alone, so a clean checkout regenerates every client without compiling one. Regenerate-and-compare took 12.9 s warm for four vendors and wrote byte-identical trees on a Mac and on Linux arm64, so it runs in the gate.

Generated packages beside the gate:
- Layout is the `rust` target's own (`src/lib.rs`, `src/apis/`, `src/models/`), which the generator fixes, and the hand-written crates' layout rules hold hand-written crates alone
- `Cargo.mustache` writes no `[lints] workspace = true`, since the workspace denies every group and the generator's module names (`action_parameters__asset_`) fail `non_snake_case`; `cargo clippy` and `cargo doc` still build every member
- Restriction lints of `[workspace.lints]` and Rasm's lint library hold hand-written code, and `cargo dylint` takes `--exclude 'zirbana-*-client'`, since its duplicate-body lint reads generated models as copies
- `cargo xtask check` regenerates each package and fails a byte that differs

Capability matrix, `crates/integrations/vendors/matrix.toml`:
- Rows are resource kinds, derived by walking BRIEF [04]'s ten companies through BRIEF [07]'s categories and DESIGN 06.1's members and forms:
  - `digitalocean.server` needs a Droplet, an SSH key, a firewall, a volume, a reserved IP
  - `aiven.cache()` needs an Aiven service
- Each row states:
  - Kind, vendor, requests and companies reaching it, operation IDs, lifecycle source, identity, ownership mark
  - Idempotency scope and retention, recoverable identifiers, secret-return rule, recovery after an ambiguous create
  - Its case under the `account` profile
- `xtask` decodes it with `serde` into typed rows for selection
- `vendors` decodes the same file into rows keyed by `plan::ResourceKind`, refusing a row naming no vendor kind and a vendor kind with no row
- No Docker, supervisor, share, or cluster kind takes a row
- Kinds count as built when their case passes under the `account` profile, and an enum variant proves no coverage
- Vendor-wide ratings form no row
- Matrix's first draft is a deliverable of this foundation, written before any vendor module

Lifecycle decoded from vendor metadata in `xtask`, written as typed tables `vendors` reads:

| [INDEX] | [VENDOR]     | [READ_BY]                                         |
| :-----: | :----------- | :------------------------------------------------ |
|  [01]   | AWS          | `serde` decode of the meta-schema form            |
|  [02]   | Google Cloud | Official `protoc` descriptor set, `prost-reflect` |
|  [03]   | Azure        | `serde` decode of the bundled document            |

Metadata each vendor publishes:
- AWS — Registry schema: `primaryIdentifier`, `createOnlyProperties`, `readOnlyProperties`, `writeOnlyProperties`, conditional create-only, `handlers`, `tagging`
- Google Cloud — `google.api.field_behavior`, `google.api.resource`, `google.longrunning.operation_info` on AIP services
- Azure — `x-ms-mutability`, `readOnly`, `x-ms-secret`, `x-ms-long-running-operation` of the bundled spec

Kubernetes lifecycle is `kubernetes`'s own, never a generated table: field managers, dry-run, `resourceVersion` and UID preconditions, and no forced ownership unless a plan states it.

Lifecycle written as typed Rust per kind, where no metadata states it: OpenAPI vendors (whose specs hold no replacement rules), Compute Engine and other Discovery APIs, polling DigitalOcean actions, convergence lag (a read lagging a finished change), action chains (IPv6 enabled as an action, disabled as a replacement), delete-before-create orders, retries honoring `Retry-After`, and readiness. No cross-vendor lifecycle language and no Terraform-generation extension enters.

Boundaries, one client per vendor serving all 3:

| [INDEX] | [BOUNDARY]       | [HOLDS]                                                                                        |
| :-----: | :--------------- | :--------------------------------------------------------------------------------------------- |
|  [01]   | Provisioned      | Machines, DNS records, buckets, tunnels, tailnet keys, secret projects, branches, mail domains |
|  [02]   | Engine bootstrap | State bucket before any state, account and token check, secret store read before a plan        |
|  [03]   | Runtime delivery | Mail and push sent, vendor events verified, deduplicated, and replayed, webhooks delivered     |

Where each boundary runs:

| [INDEX] | [BOUNDARY]       | [RUNS_IN]                          |
| :-----: | :--------------- | :--------------------------------- |
|  [01]   | Provisioned      | Operation graph, journaled, locked |
|  [02]   | Engine bootstrap | `deployment`, outside every unit   |
|  [03]   | Runtime delivery | Relay (section [08])               |

Bootstrap holds no exemption: account and credential prerequisites are stated, the state bucket's creation takes a stable identity recovered by the vendor's documented operation, and its record enters state once state exists.

Bootstrap reads in one acyclic order:
1. Inputs, read from the run's environment and never from a record inside the store:
   - State store's credential
   - Operator's or CI's age identity
   - Run's environment: CI's repository secrets, the operator's keychain
2. Bucket: the state bucket sits at the hosted object storage form the backend's `forms` names:
   - Check requires that form of a backend with machines
   - State never sits on a store its own graph creates
3. Secrets: the self-hosted secret store's records open by that identity, sealed to each operator and to CI
4. State: sealed objects open by the same identity, no root key existing apart from the recipients, and planning starts

Ledger rows the vendors' own sources need, each a `deny.toml` row with its reason, listed from the resolved feature and target graphs of the musl trial:
- `time` enters through the five direct dependents the trial's graph shows (`aws-config`, `aws-sigv4`, `aws-smithy-types`, `google-cloud-auth`, `google-cloud-wkt`):
  - Each later one (`plist`, `azure_identity`) takes its wrapper row in the change whose graph adds it
  - `jiff` stays the one time type of Zirbana's own code
- `reqwest` becomes the one HTTP client of Zirbana's own calls, since Google's, Resend's, and the generated clients use it, and `deny.toml` drops its ban
- `hyper` stays beneath `bollard`'s Docker transport, `aws-smithy-http-client`, and `tonic`:
  - Its `client::conn::http1` serves HTTP over a stream the engine opened (an SSH channel to a machine's probe or registry), which `reqwest` cannot take
- Duplicate versions take `skip` rows naming their source:
  - `syn@2`
  - `base64@0.22`, in place of today's `base64@0.23` row, since the SDKs and `reqwest` hold 0.23 and `tonic` and `bollard` 0.22
  - `rand@0.9`, `rand_core@0.9`, and `getrandom@0.3`
  - `tower-http` 0.7 under `kube-client` once a graph holds it
- `miette` stays banned: `protoc` replaces `protox`, and `prost-reflect` runs with default features off

### [02.3]-[CODE]

- `providers/src/digitalocean.rs` sizes and regions by hand — Rewrite: known names read through the generated client by `bump`
- `providers/src/lib.rs` central matches, Terraform credential names — Rewrite: vendor options in `document`, lifecycle in `vendors`
- `types/src/secret.rs` `Credential` as nested text arrays — Rewrite: one typed variable name per credential, the one its vendor's client reads
- `drivers/src/secrets.rs` Doppler by hand — Rewrite over the generated Doppler client
- `store/src/bucket.rs:112-160` Cloudflare calls, `error.rs:43-52` — Move into bootstrap of `deployment` over the Cloudflare client
- `store/src/bucket.rs:162-219`, `drivers/src/share/seaweedfs.rs:154-209` hand S3 transport — Rewrite over `aws-sdk-s3` and `aws-sdk-iam`
- `cloudflare.rs` `API`, `REGION`, `endpoint` — Keep in `vendors`' Cloudflare module
- ARCHITECTURE 02.4, 03 row [01], PLAN 02.11 trials [01] to [03] — Delete every mention of `tofu`

### [02.4]-[COSTS]

- Every lifecycle rule a provider encodes is Zirbana's per kind: ignored fields, set correlation, write-only values — `objchange.go`, `vendors-clients.md` 07.5
- Hand lifecycle is large where vendors state none: Alchemy holds 774 lines for Droplet — `vendors-clients.md` 01.3
- Spec quality sets client quality: Cloudflare needed 2,902 patch files in distilled — `vendors-clients.md` 01.1, 07.5
- Google holds no uniform resource API, and Compute Engine's protos carry no field behavior — `vendors-clients.md` 02, `compute.proto`
- Cloud Control leaves write-only properties invisible to drift and patches nested fields coarsely — `vendors-clients.md` 02
- Azure holds no generated Rust management crates beyond Key Vault — `vendors-clients.md` 04.1
- Generated clients hold no retries, pagination, or waits, which each kind's lifecycle supplies — `vendors-clients.md` 04.2
- Creation-only secrets with no import (Stripe signing secret, Tailscale auth keys) recover only by approved replacement:
  - Stripe event destination API
- Generated clients follow their spec's breaking changes, found at regeneration — `vendors-clients.md` 06

### [02.5]-[RISKS]

Trial of 2026-11-29 passed DigitalOcean, Cloudflare after its patch, Azure ARM, `aws-sdk-cloudcontrol`, `google-cloud-storage`, and `protoc` with `prost-reflect` through `cargo deny` and both musl links, and regenerated byte-identical trees on a Mac and on Linux arm64. Risks still open:
- Lifecycle source fails end to end
  - Trial: Droplet, R2 bucket with CORS and lock, Cloud Control `AWS::S3::Bucket`, GCS bucket: create, no change, drift, replace, import, delete, resume
- Stripe's client fails under the rebuilt templates
  - Trial: Stripe from `openapi.spec3.json` compiles, and a webhook endpoint's `enabled_events` leaves as `enabled_events[]`
- Status decode misreads an answer
  - Trial: Azure's bodiless 202 create returns its status and `Azure-AsyncOperation`, and an error body decodes by its status alone
- Untried SDKs break the ledger or the musl targets
  - Trial: `cargo deny check` and both musl links over `kube`, `resend-rs`, `aws-sdk-s3`, and `azure_identity`
- `aws-sdk-s3` defaults break an S3-compatible store
  - Trial: State manifest, R2, SeaweedFS, and RustFS calls with `request_checksum_calculation` at `when_required`

## [03]-[INTERFACE_DESCRIPTION]

### [03.1]-[DECISION]

Every shape Zirbana owns keeps `serde` as its one codec and `schemars` as its one description derive, and `codegen` decodes the `Schema` that `schemars` builds in process into one description by a typed decode of the wire grammar, with roles as typed values at their declaring fields and variants.

### [03.2]-[FORM]

- `schemars_derive` reads serde's own attributes through `serde_derive_internals` (`schemars_derive-1.2.3/src/ast/from_serde.rs`), so renames, tags, `deny_unknown_fields`, and defaults reach the schema as serde reads them, and no second derive parses them
- `xtask` builds `SchemaGenerator::default().root_schema_for::<Document>()` in process, and `codegen` decodes that `Schema` with `serde` into the description
- Decoding reads the wire grammar alone:
  - References, required fields, nullability, scalars, records with `additionalProperties: false`, maps, lists with `minItems`, word sets, tagged unions, `default`, and roles
  - Keyword outside that grammar fails the decode by name, and no Rust representation is inferred
- Defaults reach builders as the values `schemars` writes from `#[serde(default)]` and container defaults (probe: `"default": 7`, `"default": 0`, `"default": null`), which `schema.rs:203` drops today
- `schemars` writes a field's `default` only when the field's type implements `Serialize` and no `skip_serializing_if` meets the default (`schema_exprs.rs:714`, `_private/mod.rs:183-197`):
  - Every defaulted shape of `document` derives `Serialize`, and no defaulted field skips its own default
- `Role` is one typed enum in `document`, attached by `#[schemars(transform = ...)]` at its declaring field or variant and written as `x-zirbana`: `Builder` on a variant, `Positional(n)` on each positional field, `Identity`, `Kind`, `Keys`, `Key`, `Attach`, `Reference`, `EngineVersion`
- Tagged variants carry their `Builder` role, so the decode never reads a variant from a one-key object or a `const`
- Links name their target type by `JsonSchema::schema_name()`, so no role holds a type name as text
- Key links name the keyed map they draw from by a variant of one enum in `document` (`KeySet::Needs`, `KeySet::Settings`):
  - Map field carries `Keys(KeySet::Needs)`, and each field drawing a key from it carries `Key(KeySet::Needs)`
  - Decode pairs both ends by value, so no role holds a field name as text
- Builder modules are a typed value of the `Builder` role, `Module::Root` or `Module::Vendor(Vendor)` over the `Vendor` enum of `document`, since:
  - `module_path!()` in a variant's attribute names its enum's module (`slots`), never the vendor's
  - Serde tags are text
- Validation checks the cross-shape rules alone:
  - Duplicate positions
  - Link with no target
  - Key set with no map
  - Spellings 2 languages collide on
- One decode yields every language's spelling as overlay data (Pulumi's `language` overlays), and each writer reads that one description (Aspire's `AtsContext`)
  - Decoded description is an `insta` snapshot
- `zirbana.schema.json` at the root is that same `Schema` written for editors and review, read by no generator
- Decoding stays strict over `serde`: `tagged.rs`'s `Strict` and `Tagged`, `serde_with`'s `MapPreventDuplicates`, `nutype` checked values, and `serde_path_to_error` paths
- Decode reports the malformed value with its path and stops
- Decoded documents then run their independent checks, every refusal reported together through `validated` and `nonempty-collections` (DESIGN 02.4)
- Writers stay Zirbana's over `genco`, since no generator emits the builder form (positional, options, attach, keyed values)
- Canonical RFC 8785 bytes of requests and records come from `serde_jcs` over the same `serde` types

### [03.3]-[CODE]

- `codegen/src/schema.rs` — Rewrite as the typed decode of the wire grammar, reading `default`
- `codegen/src/description/read.rs`, `description.rs` — Rewrite: one decode over explicit roles, no inference from schema shapes
- `types/src/role.rs` — Rewrite in `document`: positions as ordinals on fields, modules and key sets as typed values
- `types/src/tagged.rs` — Keep, moved into `document`
- `nutype` text types (`Name`, `Domain`, `Key`, `Folder`) — Keep
- `codegen/src/{typescript,python}/builders.rs` — Rebuild: one language-neutral accept list, no exponential overloads
- `typescript/src/test.ts` hand wire types, worker `messages.rs` — Generated from their `JsonSchema` shapes, the session's wire types held in `document`
- `zirbana.schema.json` — Keep as the editors' file

### [03.4]-[RISKS]

- Wire form of a shape lies outside the decoded grammar
  - Trial: Decoding `Document` whole: each refusal names a keyword, each builder equals today's but for intended fixes
- `default_field_values` defaults miss the schema
  - Trial: Every defaulted field of `Document` carries its `default`, its type `Serialize`, checked in the description snapshot
- Field-level roles land beside a `$ref` the decode misreads
  - Trial: Positional field typed by a `$defs` entry decodes its role and its target together

## [04]-[LAYOUT]

### [04.1]-[DECISION]

Rust members sit at `crates/<category>/<crate>`, hand-written ones with no `src/`, each concept whole in one crate on one side of a compiler-held boundary: `document`, `codegen`, and `plan` reach no I/O client, every system crate holds its render, diff, observation, and calls together, and `deployment` alone composes the systems, state, and bootstrap.

### [04.2]-[TREE]

```text
zirbana
├── crates
│   ├── interface
│   │   ├── document     # zirbana-document: names, measures, keep and lifetimes, refusals, secrets, slots, member and vendor options, registry hosts, host words, session wire types, decode, checks, roles
│   │   ├── codegen      # zirbana-codegen: description decode, builder, app file, and CI workflow writers
│   │   ├── session      # zirbana-session: fixture session process, run-label reaping
│   │   └── cli          # zirbana-cli, binary zirbana: arguments, commands, MCP tools, exit codes
│   ├── reconciliation
│   │   ├── plan         # zirbana-plan: resolution, placement, connection values, engine folder layout, ResourceKind, Address, operations, causes, values, basis
│   │   ├── state        # zirbana-state: manifest, journal, checkpoints, locks, records, sealing, file and bucket forms
│   │   ├── shares       # zirbana-shares: share procedures inside PostgreSQL, Valkey, SeaweedFS, ClickHouse, Traefik, the work schema's install
│   │   └── deployment   # zirbana-deployment: observation, plan assembly, walk, journal writes, recovery, bootstrap, app file writes, tend's sweep
│   ├── containers
│   │   ├── docker       # zirbana-docker: endpoints (socket, Lima guest, dial-stdio), Docker's install, objects, files in containers, labels and hash, gate, port draws
│   │   ├── image        # zirbana-image: Git snapshot, build closures and recipes to LLB, BuildKit solve, registry credentials, reads, and pushes, image archives for a cluster
│   │   └── kubernetes   # zirbana-kubernetes: K3s baseline, workloads by server-side apply, port forwards
│   ├── hosts
│   │   ├── ssh          # zirbana-ssh: russh client, exec, staged writes, forwards
│   │   ├── machine      # zirbana-machine: baseline facts and converge, register of written files, Linux engine copy, tailnet join
│   │   └── supervisor   # zirbana-supervisor: launchd property lists, systemd units, reads, acts, the tend timer, log trims
│   ├── integrations
│   │   ├── vendors      # zirbana-vendors: lifecycle per vendor kind, matrix.toml, generated lifecycle tables, binary bump
│   │   ├── relay        # zirbana-relay: runtime delivery, run by the engine binary as `zirbana relay`
│   │   └── gateway      # zirbana-gateway: API key checks and limits, inference gateway, run as `zirbana gateway`
│   ├── clients
│   │   └── <vendor>     # zirbana-<vendor>-client: generated, private, one per spec-generated vendor
│   └── background-work
│       ├── worker       # zirbana-worker: core, stores, decisions, migrations, installer, Rust API; published
│       └── worker-c     # zirbana-worker-c: C interface over worker
├── packages
│   ├── javascript       # zirbana, worker (Node-API binding crate inside)
│   ├── python           # zirbana, worker (PyO3 binding crate inside)
│   ├── dotnet           # Zirbana, Zirbana.Worker
│   └── rust             # zirbana: Rust declaring package and fixture client; published
├── tests
│   ├── support
│   │   ├── testing      # zirbana-testing: stable and engine-free (section [05])
│   │   └── engine       # zirbana-testing-engine: the engine binary and its reaches (section [05])
│   ├── fixtures         # definitions/<case>: a definition per language beside its document.json
│   └── <category>/<crate>  # zirbana-<crate>-tests, mirroring crates/
├── xtask                # write, check, bump
├── docs
├── zirbana.schema.json
├── Cargo.toml  Cargo.lock  rust-toolchain.toml  rustfmt.toml  clippy.toml
├── .cargo  .config
├── package.json  pnpm-workspace.yaml  pnpm-lock.yaml
└── pyproject.toml  uv.lock
```

Each hand-written crate holds `Cargo.toml` and `lib.rs` (`main.rs` for `cli` and `relay`) beside its module files, `[lib] path = "lib.rs"`, `test = false`, `doctest = false`, `bench = false`, private modules under one root `pub use` list, and one error enum in its root; generated client packages keep the generator's layout (section [02.2]).

### [04.3]-[NAMES]

- `interface` — SHAPE 01: the planes consumers meet, Declare (`document`, `codegen`), Act (`cli`), Test (`session`)
- `document` — DESIGN 02 `[DOCUMENT]`; absorbs `types`, `catalog`, and vendor options, as every consumer takes all four
- `codegen` — Pulumi `pkg/codegen`, Dagger `cmd/codegen`; `generation` names a state generation in `plan` and NixOS
- `session` — DESIGN's fixture session
- `cli` — Typst, wasmtime, sqlx name the engine's package `-cli`; binary `zirbana`
- `reconciliation` — Desired state reconciled against observed (Compose `reconcile.go`, Kubernetes)
- `plan` — Terraform's and OpenTofu's word, whose plan phase evaluates configuration too
- `state` — OpenTofu `internal/states`, Pulumi state; replaces `store`, which collides with the Stores area
- `shares` — DESIGN's share procedure; `parts` names a broad word over one kind
- `deployment` — Pulumi `pkg/resource/deploy`, whose `Deployment` runs steps over a journaled snapshot
- `containers` — OCI's word for what `docker`, `image`, and `kubernetes` build and run; BRIEF's Compute spans `hosts` too
- `docker`, `image`, `kubernetes` — Each system's name; `image` is the OCI image specification's word
- `hosts`, `ssh`, `machine`, `supervisor` — Computers the engine reaches; the protocol's name; SHAPE's kind; launchd's and systemd's word
- `integrations`, `vendors`, `relay`:
  - `integrations` — BRIEF [07] area [10]
  - `vendors` — SHAPE's vendor modules
  - `relay` — Field's word for a program receiving and forwarding messages, as SMTP and webhook relays do
- `clients`, `<vendor>` — openapi-generator's output, an API client per vendor; a child omits its parent's word
- `background-work`, `worker` — BRIEF [07] area [07]; Temporal's and apalis's `worker`
- `ResourceKind`, `StateUnit` — `Kind` names the declaration identity kinds of `document`, and `Unit` a systemd unit and a container's command

Binary name: private package `zirbana-cli` with `[[bin]] name = "zirbana"`, since the published Rust declaring package owns `zirbana` on crates.io and Cargo refuses 2 members of one name; the installed program has one name.

### [04.4]-[DIRECTIONS]

- `document` names no member; `codegen` and `plan` read `document` alone
- `state` reads `plan` and `document`, and `ssh` reads `document`
- System crates (`docker`, `image`, `kubernetes`, `machine`, `supervisor`, `shares`, `vendors`) read `plan` and `document`
- `docker`, `image`, `kubernetes`, `machine`, and `supervisor` read `ssh`; `image` and `machine` read `docker`; `shares` reads `worker` for the work schema's installer; `vendors` reads the `clients` packages
- `relay` and `gateway` read `document`, `worker`, and the `clients` packages and official SDKs they call, and `cli` alone reads them
- `deployment` reads `plan`, `state`, `codegen`, `ssh`, and every system crate
- `session` reads `deployment`, `document`, `plan`, and `docker` for run-label reaping; `cli` reads `session`, `deployment`, `codegen`, `document`, `plan`, `supervisor` for `zirbana probe`, `relay`, and `gateway`, and stays a thin entry
- `worker` reads no engine crate, and `worker-c` and the binding crates read `worker`
- `xtask` reads `document`, `codegen`, and `worker` with its `schemars` feature, and `bump` runs `vendors`' `bump` binary in place of naming a client
- `zirbana-testing` reads no engine crate, and `zirbana-testing-engine` reads `zirbana-testing` and the engine binary through Cargo's artifact edge
- `cargo xtask check` fails when the resolved closure of `document`, `codegen`, or `plan` reaches one of the crates below, since `deny.toml` wrappers check direct edges alone (`deny.toml:17-20`, `bans.rs:570-575`):
  - `tokio`, `hyper`, `reqwest`, `bollard`, `russh`, `kube`, `sqlx`, `redis`, `fs-err`, `tempfile`, `ignore`, `gix`, `sysinfo`, `rustix`, `cargo_metadata`
  - Any `aws-*`, `azure_*`, or `google-cloud-*` crate, or a `clients` package
- Manifests group rows by responsibility with dividers (`[PACKAGE]`, `[TARGETS]`, `[DEPENDENCIES]`, `[LINTS]`), and the root catalog by responsibility, never by vendor

Cycles and leaks of the proposal and its first moves, and where each breaks:
- `plan`'s closed `ResourceKind` held system bodies; systems read `plan`
  - Break: `ResourceKind` is a unit enum; bodies stay in each system, and `deployment` holds the closed `Resource` enum over them
- Walk in `plan` wrote `state`; `state` read `plan`
  - Break: Walk and journal writes sit in `deployment`, above both
- `state`'s bucket bootstrap called `vendors`; `vendors` read `plan`
  - Break: Bootstrap sits in `deployment`, and `state` opens a bucket it is handed
- `xtask` derived selection from `vendors`, which needs generated clients
  - Break: Selection reads `matrix.toml` and pins alone
- `xtask bump` wrote size tables through generated clients
  - Break: `vendors`' `bump` binary writes them, and `cargo xtask bump` runs it
- `refusal.rs` into `document` named `registry.rs`'s `Registry`, moved into `image`
  - Break: Registry hosts and `HUB_KEY` in `document`; `DOCKER_AUTH_CONFIG`, credentials, reads, and pushes in `image`
- `host.rs` into `supervisor`, named by `document`, `plan`, `ssh`, and `docker`
  - Break: `Os`, `Scope`, and `Supervisor` in `document`
- `folder.rs` into `docker`, read by `supervisor`, `image`, `session`, and `state`
  - Break: The engine folder's layout, pure, in `plan`
- `tend.rs` into `supervisor` read Docker objects and snapshots
  - Break: Each system's expiry and trims in its crate, the sweep composed in `deployment`
- `variables.rs` into `session`, read by `exec` in `deployment` below it
  - Break: Connection values in `plan`, the fixture protocol alone in `session`
- `cli/src/resources` into `codegen` wrote files and ran `cargo metadata`
  - Break: Writers in `codegen` over values, file reads, Cargo calls, and writes in `deployment`
- `fetch.rs` into `machine`, called by `docker` for `limactl` and Docker's install script
  - Break: Each owner fetches its pins over `reqwest`; `docker` owns Docker's install, which `machine` calls for a baseline
- `docker` ran the builds and pushes `image` holds, and `image` reads `docker`
  - Break: `image` builds and pushes, and `deployment` orders it before the container and hands `docker` the image's digest
- Session wire types in `session`, above `deployment`, generated by `xtask`
  - Break: Wire types in `document`
- `shares` read Docker's archive, signalled a pooler, and reached ports on this computer
  - Break: Files in containers are `docker` kinds whose bytes `shares` renders, and `shares` connects at an address `deployment` opens
- `planner/src/docker/registry.rs` into `docker` and `drivers/src/registry.rs` into `image`
  - Break: Registry credentials and calls whole in `image`

Leak of the proposal: `document` read `catalog` (`sqlx`, `redis` procedures) and `vendors` (SDK clients), and `codegen` and `xtask` read `document`, so every client linked into generation. Procedures moved to `shares`, clients to `clients` and `vendors`, and resolution into `plan`, which names no system.

### [04.5]-[MOVES]

- `types/src/{identity,keep,measure,refusal,secret,category,role,tagged,host}.rs` — `document`, `identity.rs` split by concept
- `types/src/registry.rs` — Registry hosts and `HUB_KEY` to `document`; `DOCKER_AUTH_CONFIG` decode and credentials to `image`
- `document/src/*`, `catalog/src/*` options, pins, images, share plans, `catalog/src/bases.rs` option types, `providers/src/*` options — `document`
- `drivers/src/share/{postgres,valkey,seaweedfs,traefik}.rs`, `planner/src/share.rs`, `proxy.rs` — `shares`
- `drivers/src/secrets.rs`, `providers/src/*` calls — `vendors`
- `resolver/src/*`, `planner/src/{plan,variables,folder}.rs` — `plan`, rewritten
- `executor/src/lib.rs` — `deployment`, rewritten
- `store/src/{bucket,error}.rs`, `record.rs` records and secret draws, `file.rs` `files` and `updated` — `state`
- `store/src/record.rs` `ported` — `docker`
- `planner/src/docker{.rs,/access,deadline,guest,probe}`, `drivers/src/docker{.rs,/access,context,guest,probe,sweep}.rs` — `docker`
- `drivers/src/{git,registry}.rs`, `drivers/src/docker/{solve,registry}.rs`, `planner/src/docker/registry.rs`, `catalog/src/bases.rs` recipes, `catalog/src/bases/*` — `image`
- `drivers/src/ssh.rs` — `ssh`
- `drivers/src/fetch.rs` — `fetched` and `installed` at each owner over `reqwest`; `exchanged` at `supervisor` and `image` over `hyper`
- `planner/src/machine.rs`, `drivers/src/machine.rs` — `machine`
- `planner/src/supervisor{.rs,/}`, `drivers/src/supervisor{.rs,/}` — `supervisor`
- `planner/src/tend.rs` — Container expiry to `docker`, daemon and log trims to `supervisor`, snapshot and root trims to `image`, the sweep to `deployment`
- `planner/src/session.rs`, `cli/src/commands/session{.rs,/}` — `session`, its wire types to `document`
- `cli/src/commands/{plan,apply,up,unlock,tend,exec}.rs` logic, `local.rs` — `deployment`; `local.rs` dissolved
- `cli/src/resources{.rs,/}` — Writers to `codegen`; file reads, `cargo metadata`, and writes to `deployment`
- `codegen/src/*` — `codegen`
- `worker/*` — `background-work/worker`
- `drivers/src/lib.rs` `locked` and `tried`, `store/src/file.rs` `written` — Dissolved: each owner calls `fs-err`'s `File::lock` and `try_lock` and `tempfile`'s `NamedTempFile::persist`
- `drivers/src/error.rs`, `planner/src/{lib,error}.rs`, `store/src/exchange.rs`, `types`, `catalog`, `providers`, `resolver`, `executor` — Deleted

### [04.6]-[RISKS]

- Pure crate gains a client through a new edge
  - Trial: `cargo xtask check` over a branch adding `tokio` to `plan` fails by name
- `document` grows past one concept's folder form
  - Trial: Concept folders under its root (`members/`, `vendors/`) with each module private
- `deployment`'s closed `Resource` enum drifts from `ResourceKind`
  - Trial: Each system's object constructor sets its address from its own body, and a mismatch is unstatable
- Moves leave an edge [04.4] does not draw
  - Trial: `cargo deny check` over `deny.toml` rows written from the edges of [04.4] alone, each refusing the rest

## [05]-[TESTS]

### [05.1]-[DECISION]

Suites sit under `tests/` mirroring `crates/`, one package per tested crate, and every case of a crate's subject sits in that crate's suite, whatever it needs. A case needing a system outside the process and the computer's own tools sits in a module named for that system, and nextest profiles select by those names: the default profile runs every case whose system the gate's computers hold, and cases needing a remote machine or a vendor account run under a profile of their own inside the same suites. No package holds tests apart: `live-tests` is deleted, and no acceptance package replaces it. A selected case whose prerequisite is missing fails, and no case skips.

Owner instruction of 2026-11-29: a split of tests into live and normal is removed unless a real reason survives. Section [05.5] tests each reason a separate package could rest on, and none survives.

### [05.2]-[NEEDS]

Every test function of `tests`, `live-tests`, `crates/worker/tests`, and `xtask/tests` at 2026-11-29, 544 functions over 1,568 listed cases (`cargo nextest list --workspace --ignore-default-filter --run-ignored all`), classed by the most demanding system each reaches:

| [INDEX] | [NEEDS]                             | [FUNCTIONS] |
| :-----: | :---------------------------------- | ----------: |
|  [01]   | Nothing past the process and the OS |         348 |
|  [02]   | Local tools                         |          78 |
|  [03]   | Public registries, no credential    |           3 |
|  [04]   | Local Docker                        |          75 |
|  [05]   | This Mac's launchd                  |           8 |
|  [06]   | Lima guest                          |           8 |
|  [07]   | Linux systemd                       |          10 |
|  [08]   | Remote machine                      |           5 |
|  [09]   | Vendor credentials                  |           9 |

Where the functions of each need sit:
- Nothing past the process and the OS — 293 of `tests`, the 18 of `here`, the worker's 33, `xtask`'s 4
  - Engine binary, `/bin/sh`, loopback sockets, ptys, and files count as nothing
- Local tools — `node`, `tsc`, `uv`, `ty`, `rustc`, `dotnet`, `cargo metadata` in 60 of `tests`; `git` in the 17 of `snapshot_equals_git`; npm, pnpm, uv, NuGet in one
- Public registries, no credential — Anonymous reads of `registry_read_answers_a_pull` against ghcr.io, quay.io, Docker Hub
- Local Docker:
  - 25 of the worker's PostgreSQL store, 8 hand changes, 6 applies, the bases, images, shares, parts, sessions, `up`, and each outer container case
- This Mac's launchd — `launchd_keeps_a_job` 3, `supervisor_carries_out_a_plan` 4, `tend_sweeps_this_computer` 1, which needs Docker too
- Lima guest — `baseline_converges`, `docker_installs_on_linux` (its outer and inner case), `guest_starts_under_its_home`, `lima_alone_runs_docker`, `ssh_holds_a_bare_machine`
- Linux systemd — Inner cases of `systemd_keeps_a_unit`, run inside six distributions' privileged containers by one outer Docker case
- Remote machine — `ssh_reaches_docker_on_a_machine` 3, `registry_reaches_a_machine` 1, `image_builds_over_grpc` 1, through `ZIRBANA_TRIAL_MACHINE`
- Vendor credentials — `store_locks_a_unit` 4, `signed_pull_reaches_the_daemon` 2, `registry_read_answers_a_pull` 2, `plan_reads_the_secret_store` 1

Facts this count settles against the earlier readings:
- `here::` cases reach nothing outside the process: a fake socket, a stand-in `limactl`, loopback probes, and files
  - They sat in `live-tests` only because `tests` named every engine crate but `drivers`
- `here/unmanaged.rs` writes and removes files with no manager, so it needs no launchd, and the launchd row of `code-live.md` 05 listing it is corrected here
- `snapshot_equals_git.rs` reaches `git` and `git daemon` on loopback alone
- No case of `tests` needs Docker, a machine, or a vendor; 60 of them need a local runtime or compiler, and every case of `tests/src/commands` runs the engine binary
- Peers keep this split: Omicron's `default-filter = 'all() - package(omicron-live-tests) - package(end-to-end-tests)'` (`.config/nextest.toml:54` at `0e39fae9`) runs CockroachDB and ClickHouse cases in the ordinary run and keeps only deployed-rack tests apart
  - Bollard and testcontainers need Docker in every test, with features choosing transports (`test-architecture.md` 04, 10)

### [05.3]-[FORM]

Suites:
- `tests/<category>/<crate>/` holds `Cargo.toml` (package `zirbana-<crate>-tests`, `[[test]] name = "<crate>" path = "main.rs"`), `main.rs`, case modules by subject, `snapshots/`, and `fixtures/` where its cases read a tree
- Suites exist only for crates holding real cases
  - No case is added for coverage, and a case stays where it fails for a fault a person could make and no other case fails for it
- Cases driven through the `zirbana` binary sit in the suite of the crate holding the logic they prove, reading the binary through `zirbana-testing-engine`
- Support splits by the toolchain each half builds on:
  - Cargo's artifact edge builds the nightly engine with whatever `rustc` runs, and a stable `rustc` refuses its feature gates
  - `tests/support/testing` is `zirbana-testing`, stable Rust and free of engine crates, so the worker suite builds on stable:
    - One home per case, one run label every object carries, one bounded wait on a system's own signal
    - One prerequisite check failing its case, one error type
  - `tests/support/engine` is `zirbana-testing-engine`, on the engine's nightly over `zirbana-testing`: the engine binary through Cargo's artifact edge, one Docker reach, one Lima stand-in

Need modules:
- Cases needing an outside system sit in a module named for it, the innermost module above the case:
  - `docker`: a Docker daemon, a container, a `dind`, or a K3s cluster in Docker
  - `lima`: a Lima guest
  - `remote`: a machine on the tailnet
  - `account`: a vendor account's credentials
- `inside` holds cases an outer case runs inside a guest or container it made:
  - Outer case runs them through the suite binary built for musl Linux and libtest's own filter
  - No profile selects `inside`
- Need words (`docker`, `lima`, `remote`, `account`, `inside`) and platform words (`macos`, `linux`) are reserved, naming no subject module, so `test(/(^|::)docker::/)` matches exactly the cases needing Docker
- Cases needing 2 systems sit under the one fewer computers hold: `remote` and `account` over `docker`, `lima` over `docker`
- Cases needing nothing, local tools, launchd, or a public registry sit in their subject module with no need module:
  - Every runner holds the tools `mise install` sets
  - Every macOS runner holds launchd
  - Every runner reaches the public registries
- `#[cfg]` sits on `mod` lines alone:
  - Platform cases (launchd, the Mac's Docker endpoints) sit in a `macos` module beneath their subject
  - `lima` modules take `#[cfg(target_os = "macos")]`, `inside` modules `#[cfg(target_os = "linux")]`
  - Cases of a feature sit in a module whose `mod` line takes `#[cfg(feature = ..)]`
  - No subject module and no snapshot case is gated, and no file repeats its `mod` line's choice
- `#[ignore]` leaves the workspace: the ten inner systemd cases and the inner Docker install case become `inside` cases

Prerequisites, services, cleanup:
- Cases check their prerequisites at start, and a missing tool, daemon, guest, machine, or credential fails the selected case
- Disposable services start once per run through nextest setup scripts (`[scripts.setup.*]`, `experimental = ["setup-scripts"]`, which nextest 0.9.152 requires):
  - Scripts are filtered to the `docker` modules that read them
  - Scripts export addresses through `NEXTEST_ENV`, since nextest runs each test in its own process
- Worker suite's PostgreSQL cases read the setup script's server:
  - Suite stays free of the engine crates `postgres_store_keeps_its_work.rs:21-26` reaches to start PostgreSQL today
- Databases per case come from SQLx's test facilities, and installation cases run the worker's own installer
- Cleanup runs apart from the feature under test, and a serialization constraint (`sweep`, `threads-required`) goes once the run label isolates the objects its cases share

Conformance and snapshots:
- `tests/fixtures/definitions/<case>/` holds a definition per language beside one reviewed `document.json`
- `codegen` suite runs `zirbana emit` over each case in all four languages through `insta::glob!`, which walks the folder at run time and reports every failing case
- Conformance needs node, uv, and the .NET SDK, which `mise install` sets, and a missing runtime fails the case
- Generated app files are snapshots, compiled by their language's compiler in the same suite
- Snapshots run under `cargo insta test --check --unreferenced reject` over every suite under each runner's profile
  - No case of a need module holds a snapshot and no snapshot case is platform-gated, so every profile and platform references every snapshot
- Worker suite runs targeted on stable twice, without features and with `--features postgres`, under `CARGO_RESOLVER_FEATURE_UNIFICATION = "package"`, as `gate:clippy-stable` already sets:
  - Its PostgreSQL cases sit in `postgres::docker`, the `mod postgres` line taking `#[cfg(feature = "postgres")]`
  - Under `hosted-mac` they leave with every `docker` module, so this Mac and the Linux runner run them
- Metrics counts, lexical I/O scans, and checker self-tests stay deleted; the closure rule of section [04.4] runs in `cargo xtask check`

### [05.4]-[SELECTION]

Profiles of `.config/nextest.toml`, each inheriting every key of `default` but its filter:

| [INDEX] | [PROFILE]    | [DEFAULT_FILTER]                                               |
| :-----: | :----------- | :------------------------------------------------------------- |
|  [01]   | `default`    | `not test(/(^\|::)(remote\|account\|inside)::/)`               |
|  [02]   | `hosted-mac` | `not test(/(^\|::)(docker\|lima\|remote\|account\|inside)::/)` |
|  [03]   | `remote`     | `test(/(^\|::)remote::/)`                                      |
|  [04]   | `account`    | `test(/(^\|::)account::/)`                                     |

Where each profile runs:

| [INDEX] | [PROFILE]    | [RUNS_ON]                                                                                                                 |
| :-----: | :----------- | :------------------------------------------------------------------------------------------------------------------------ |
|  [01]   | `default`    | `mise run gate` on this Mac (Colima's Docker, Lima, launchd) and on the Linux x64 runner (Docker, systemd)                |
|  [02]   | `hosted-mac` | Hosted macOS arm64 runner, whose gate row sets `NEXTEST_PROFILE = "hosted-mac"`, as its image holds no Docker and no Lima |
|  [03]   | `remote`     | By hand on a computer reaching the machine `ZIRBANA_TRIAL_MACHINE` names                                                  |
|  [04]   | `account`    | By hand with the vendor credentials its cases read; `-E` narrows to one vendor, never the tokens set                      |

- Overrides of today's `live` profile move to `default`, each keyed by module path (`test(/^guest::lima::/)`), with its measured times and test groups (`lima`, `image`) kept
- Runner capability, read on 2026-11-29: `actions/runner-images` `images/macos/macos-26-arm64-Readme.md` lists no Docker, Colima, Lima, or QEMU, and `images/ubuntu/Ubuntu2604-Readme.md` lists Docker Server 29.4.2 and systemd 259.9
  - Nextest's per-platform `default-filter` (an override with `platform`, since 0.9.84) cannot tell this Mac from the hosted Mac, both `aarch64-apple-darwin`, so the hosted row names its profile
- `cargo insta test --test-runner nextest` starts nextest in the environment it inherits, so `NEXTEST_PROFILE` reaches it (inferred from its spawning `cargo nextest run`)

### [05.5]-[PACKAGES]

Each reason a package apart could rest on, tested:

| [INDEX] | [REASON]                         | [VERDICT]            |
| :-----: | :------------------------------- | :------------------- |
|  [01]   | Build-graph closure              | No package           |
|  [02]   | Engine-free stable worker suite  | No package           |
|  [03]   | Dependency only those cases need | No package           |
|  [04]   | Feature unification              | No package           |
|  [05]   | Nightly features                 | No package           |
|  [06]   | Run time                         | No package           |
|  [07]   | Runners lacking a system         | Profile, no package  |
|  [08]   | Remote machines and accounts     | Profile, same suites |

Finding behind each reason:
- Build-graph closure — `tests/Cargo.toml` named every engine crate but `drivers`, and `live-tests/Cargo.toml` named `drivers`
  - Each crate's suite names its own crate, so the docker suite names `zirbana-docker` and the edge that split `here::` is gone
- Engine-free stable worker suite — `postgres_store_keeps_its_work.rs` reaches `zirbana_catalog`, `zirbana_drivers`, `zirbana_planner` only to start PostgreSQL; a setup script's server leaves the suite naming `zirbana-worker` and `zirbana-testing` alone
- Dependency only those cases need:
  - `live-tests`' dev-dependencies `bollard`, `russh`, `redis`, `sqlx`, the S3 client, `oci-spec` are each a dependency of the crate whose suite takes the case (section [04.5])
    - Suites link nothing their crate's build lacks (inferred for crates not yet written)
- Feature unification — `live-tests` sets `zirbana-worker = { features = ["postgres"] }`, unifying `postgres` into every workspace build
  - Worker suite's own `postgres` feature forwards it, and the stable pair runs under package unification
- Nightly features — `live.rs` holds `#![feature(deref_patterns, error_reporter, exit_status_error)]`, which engine suites build under the engine's nightly; `postgres_store_keeps_its_work.rs` holds no feature attribute, so it builds on stable
- Run time — `nextest.toml` records `engine_binary_arrives` at 415 to 441 s, Lima cases at 40 to 189 s one at a time, member image builds at 30 to 484 s
  - Packages select nothing a filter does not, and groups and slow limits carry the time in one profile
- Runners lacking a system — The macOS arm64 runner holds no Docker or Lima, a fact of one computer that the `hosted-mac` profile states
- Remote machines and accounts:
  - No runner holds the tailnet machine or the vendor tokens
  - Vendor cases spend paid resources, which every peer keeps off the ordinary path (`test-architecture.md` 10 row 06)

### [05.6]-[CODE]

- `tests/src/*`, `tests/fixtures/*` — Kept bodies move by subject into their crate's suite by section [05.8], rows cut to one per partition
- `live-tests/*` — Kept bodies move into their crate's suite under need modules by section [05.8]; the package, `live.rs`, and its targets go
- `crates/worker/tests/*` — Move to `tests/background-work/worker`, one case list over both stores, the PostgreSQL cases under `postgres::docker`
- `xtask/tests/generated.rs` — Keep
- `.config/nextest.toml` `here::` filter, profile `live` — The four profiles of section [05.4]; `live`'s overrides join `default` keyed by module path; `sweep` and `threads-required` go once run labels isolate cases
- `.config/mise.toml` `gate:nextest-stable` — Add `CARGO_RESOLVER_FEATURE_UNIFICATION = "package"`, the suite target `zirbana-worker-tests`, and `--features postgres` in place of `--all-features`
- `#[ignore]` on 11 inner cases — `inside` modules, their `mod` lines under `#[cfg(target_os = "linux")]`
- `.github/workflows/gate.yml` macOS arm64 row — `env: { NEXTEST_PROFILE: hosted-mac }` on its `mise run gate` step

### [05.7]-[RISKS]

- Setup script's service outlives a killed run
  - Trial: Kill a default run mid-case: the run label reaps its containers
- `insta::glob!` hides one language's failure behind another's
  - Trial: Break one Python builder: the run names that case and language
- Gate time on this Mac grows past use
  - Trial: Time one `mise run gate` and record each group's wall time beside its override
- Subject module takes a need word
  - Trial: `cargo nextest list -P hosted-mac` on this Mac names no case reaching Docker or Lima
- `inside` case runs on a developer's Linux host
  - Trial: `cargo nextest list` on Linux under every profile lists no `inside::` case

### [05.8]-[MAP]

Every current test file, its destination, and the profile selecting it. Suites are named by crate (`docker` is `tests/containers/docker`), a path `<subject>::<need>` names the module holding the cases, and `hosted-mac` selects every `default` row outside a `docker` or `lima` module. Function counts are from the listing of section [05.2], `resources.rs` recounted after its app-file cases grew.

| [INDEX] | [CURRENT]                                                 | [FUNCTIONS] | [NEEDS]                                                |
| :-----: | :-------------------------------------------------------- | ----------: | :----------------------------------------------------- |
|  [01]   | `tests/Cargo.toml`, `tests/src/lib.rs`                    |           - | -                                                      |
|  [02]   | `tests/src/commands.rs`                                   |           - | -                                                      |
|  [03]   | `tests/src/access.rs`                                     |           5 | Nothing                                                |
|  [04]   | `tests/src/apps.rs`                                       |           8 | Nothing                                                |
|  [05]   | `tests/src/bases.rs`                                      |          12 | Nothing 11, `cargo metadata` 1                         |
|  [06]   | `tests/src/bucket.rs`                                     |           3 | Nothing                                                |
|  [07]   | `tests/src/builders.rs`                                   |          20 | `node`, `tsc`, `uv`, `ty` 13, nothing 7                |
|  [08]   | `tests/src/catalog.rs`                                    |           9 | Nothing                                                |
|  [09]   | `tests/src/commands/emit.rs`                              |          23 | `node` or `python3` 21, nothing 2                      |
|  [10]   | `tests/src/commands/exec.rs`                              |          10 | `node`                                                 |
|  [11]   | `tests/src/commands/plan.rs`                              |           4 | `node`                                                 |
|  [12]   | `tests/src/commands/session.rs`                           |          10 | Nothing                                                |
|  [13]   | `tests/src/commands/tend.rs`                              |           5 | Nothing, macOS                                         |
|  [14]   | `tests/src/commands/unlock.rs`                            |           3 | `node`                                                 |
|  [15]   | `tests/src/deadline.rs`                                   |           3 | Nothing                                                |
|  [16]   | `tests/src/docker.rs`                                     |          20 | Nothing                                                |
|  [17]   | `tests/src/document.rs`                                   |           5 | Nothing                                                |
|  [18]   | `tests/src/environments.rs`                               |           9 | Nothing                                                |
|  [19]   | `tests/src/executor.rs`                                   |           4 | Nothing                                                |
|  [20]   | `tests/src/files.rs`                                      |           6 | Nothing                                                |
|  [21]   | `tests/src/guest.rs`                                      |           7 | Nothing                                                |
|  [22]   | `tests/src/homes.rs`                                      |           3 | Nothing                                                |
|  [23]   | `tests/src/identity.rs`                                   |           6 | Nothing                                                |
|  [24]   | `tests/src/instances.rs`                                  |           6 | Nothing                                                |
|  [25]   | `tests/src/keep.rs`                                       |           7 | Nothing                                                |
|  [26]   | `tests/src/launchd.rs`                                    |           4 | Nothing                                                |
|  [27]   | `tests/src/local.rs`                                      |           7 | Nothing                                                |
|  [28]   | `tests/src/machine.rs`                                    |           1 | Nothing                                                |
|  [29]   | `tests/src/members.rs`                                    |           2 | Nothing                                                |
|  [30]   | `tests/src/parts.rs`                                      |          11 | Nothing                                                |
|  [31]   | `tests/src/placement.rs`                                  |           6 | Nothing                                                |
|  [32]   | `tests/src/plan.rs`                                       |           6 | Nothing                                                |
|  [33]   | `tests/src/probe.rs`                                      |           4 | Nothing                                                |
|  [34]   | `tests/src/proxy.rs`                                      |           2 | Nothing                                                |
|  [35]   | `tests/src/registry.rs`                                   |          19 | Nothing                                                |
|  [36]   | `tests/src/resolver.rs`                                   |           4 | Nothing                                                |
|  [37]   | `tests/src/resources.rs`                                  |          22 | `node`, `python`, `tsc`, `rustc`, `dotnet`, or nothing |
|  [38]   | `tests/src/routes.rs`                                     |           5 | Nothing                                                |
|  [39]   | `tests/src/secrets.rs`                                    |           1 | Nothing                                                |
|  [40]   | `tests/src/session.rs`                                    |           5 | Nothing                                                |
|  [41]   | `tests/src/shares.rs`                                     |          10 | Nothing                                                |
|  [42]   | `tests/src/spellings.rs`                                  |           3 | Nothing                                                |
|  [43]   | `tests/src/store.rs`                                      |          10 | Nothing                                                |
|  [44]   | `tests/src/supervisor.rs`                                 |          16 | Nothing                                                |
|  [45]   | `tests/src/systemd.rs`                                    |           5 | Nothing                                                |
|  [46]   | `tests/src/tend.rs`                                       |          12 | Nothing                                                |
|  [47]   | `tests/src/users.rs`                                      |           5 | Nothing                                                |
|  [48]   | `tests/src/variables.rs`                                  |           5 | Nothing                                                |
|  [49]   | `tests/src/vendors.rs`                                    |           3 | Nothing                                                |
|  [50]   | `tests/src/work.rs`                                       |           3 | Nothing                                                |
|  [51]   | `tests/src/snapshots/*.snap` (131)                        |           - | -                                                      |
|  [52]   | `tests/fixtures/definitions/`, `tsconfig.json`            |           - | -                                                      |
|  [53]   | `tests/fixtures/resources/`                               |           - | -                                                      |
|  [54]   | `tests/fixtures/bases/`, `tests/fixtures/store/`          |           - | -                                                      |
|  [55]   | `live-tests/Cargo.toml`, `live-tests/tests/live.rs`       |           - | -                                                      |
|  [56]   | `live-tests/tests/support.rs`                             |           - | -                                                      |
|  [57]   | `live-tests/tests/here.rs`                                |           6 | Nothing                                                |
|  [58]   | `live-tests/tests/here/answered.rs`                       |          10 | Nothing                                                |
|  [59]   | `live-tests/tests/here/unmanaged.rs`                      |           2 | Nothing, macOS                                         |
|  [60]   | `live-tests/tests/snapshot_equals_git.rs`                 |          17 | `git`                                                  |
|  [61]   | `live-tests/tests/engine_binary_arrives.rs` and tree      |           2 | `npm`, `pnpm`, `uv`, NuGet 1; Docker 1                 |
|  [62]   | `live-tests/tests/registry_read_answers_a_pull.rs`        |           6 | Public registries 3, Docker 1, credentials 2           |
|  [63]   | `live-tests/tests/apply_brings_docker_to_local.rs`        |           6 | Docker                                                 |
|  [64]   | `live-tests/tests/bases_build_an_app.rs` and tree         |           6 | Docker                                                 |
|  [65]   | `live-tests/tests/database_share_holds_its_grants.rs`     |           2 | Docker                                                 |
|  [66]   | `live-tests/tests/docker_answers_at_the_named_version.rs` |           1 | Docker                                                 |
|  [67]   | `live-tests/tests/fixture_gives_each_test_a_database.rs`  |           3 | Docker                                                 |
|  [68]   | `live-tests/tests/image_builds_over_grpc.rs`              |           4 | Docker 3, remote machine 1                             |
|  [69]   | `live-tests/tests/member_image_reaches_one_digest.rs`     |           5 | Docker                                                 |
|  [70]   | `live-tests/tests/parts_start_under_up.rs`                |           2 | Docker                                                 |
|  [71]   | `live-tests/tests/plan_sees_a_hand_change.rs`             |           8 | Docker                                                 |
|  [72]   | `live-tests/tests/postgres_image_holds_its_extensions.rs` |           2 | Docker                                                 |
|  [73]   | `live-tests/tests/postgres_store_keeps_its_work.rs`       |          25 | Docker                                                 |
|  [74]   | `live-tests/tests/queue_share_sends_once.rs`              |           1 | Docker                                                 |
|  [75]   | `live-tests/tests/ready_holds_until_the_probe_passes.rs`  |           1 | Docker                                                 |
|  [76]   | `live-tests/tests/session_outlives_its_caller.rs`         |           2 | Docker                                                 |
|  [77]   | `live-tests/tests/shares_of_valkey_and_seaweedfs.rs`      |           3 | Docker                                                 |
|  [78]   | `live-tests/tests/traffic_renews_a_deadline.rs`           |           1 | Docker                                                 |
|  [79]   | `live-tests/tests/up_serves_an_app.rs`                    |           1 | Docker                                                 |
|  [80]   | `live-tests/tests/systemd_keeps_a_unit.rs` and tree       |          11 | Docker 1, Linux systemd 10                             |
|  [81]   | `live-tests/tests/launchd_keeps_a_job.rs`                 |           3 | `launchd`, macOS                                       |
|  [82]   | `live-tests/tests/supervisor_carries_out_a_plan.rs`       |           4 | `launchd`, macOS                                       |
|  [83]   | `live-tests/tests/tend_sweeps_this_computer.rs`           |           1 | `launchd` and Docker, macOS                            |
|  [84]   | `live-tests/tests/baseline_converges.rs`                  |           1 | Lima, macOS                                            |
|  [85]   | `live-tests/tests/docker_installs_on_linux.rs`            |           2 | Lima 1, inside its guest 1                             |
|  [86]   | `live-tests/tests/guest_starts_under_its_home.rs`         |           2 | Lima, macOS                                            |
|  [87]   | `live-tests/tests/lima_alone_runs_docker.rs`              |           2 | Lima, macOS                                            |
|  [88]   | `live-tests/tests/ssh_holds_a_bare_machine.rs`            |           1 | Lima, macOS                                            |
|  [89]   | `live-tests/tests/ssh_reaches_docker_on_a_machine.rs`     |           3 | Remote machine                                         |
|  [90]   | `live-tests/tests/registry_reaches_a_machine.rs`          |           1 | Remote machine                                         |
|  [91]   | `live-tests/tests/signed_pull_reaches_the_daemon.rs`      |           2 | Credentials, Docker                                    |
|  [92]   | `live-tests/tests/store_locks_a_unit.rs`                  |           4 | Credentials, Docker                                    |
|  [93]   | `live-tests/tests/plan_reads_the_secret_store.rs`         |           1 | Credentials, Docker                                    |
|  [94]   | `crates/worker/tests/main.rs`                             |           - | -                                                      |
|  [95]   | `crates/worker/tests/decisions.rs`                        |           8 | Nothing                                                |
|  [96]   | `crates/worker/tests/memory.rs`                           |           8 | Nothing                                                |
|  [97]   | `crates/worker/tests/messages.rs`, `messages/` (15)       |           9 | Nothing                                                |
|  [98]   | `crates/worker/tests/task.rs`                             |           8 | Nothing                                                |
|  [99]   | `xtask/tests/generated.rs`                                |           4 | Nothing                                                |

Suite and profile of each file:

| [INDEX] | [CURRENT]                                                 | [SUITE]          | [SELECTED_BY]             |
| :-----: | :-------------------------------------------------------- | :--------------- | :------------------------ |
|  [01]   | `tests/Cargo.toml`, `tests/src/lib.rs`                    | Each             | -                         |
|  [02]   | `tests/src/commands.rs`                                   | -                | -                         |
|  [03]   | `tests/src/access.rs`                                     | `docker`         | `default`                 |
|  [04]   | `tests/src/apps.rs`                                       | `document`       | `default`                 |
|  [05]   | `tests/src/bases.rs`                                      | `image`          | `default`                 |
|  [06]   | `tests/src/bucket.rs`                                     | `state`          | `default`                 |
|  [07]   | `tests/src/builders.rs`                                   | `codegen`        | `default`                 |
|  [08]   | `tests/src/catalog.rs`                                    | `plan`           | `default`                 |
|  [09]   | `tests/src/commands/emit.rs`                              | `cli`            | `default`                 |
|  [10]   | `tests/src/commands/exec.rs`                              | `deployment`     | `default`                 |
|  [11]   | `tests/src/commands/plan.rs`                              | `cli`            | `default`                 |
|  [12]   | `tests/src/commands/session.rs`                           | `session`        | `default`                 |
|  [13]   | `tests/src/commands/tend.rs`                              | `supervisor`     | `default`                 |
|  [14]   | `tests/src/commands/unlock.rs`                            | `cli`            | `default`                 |
|  [15]   | `tests/src/deadline.rs`                                   | `docker`         | `default`                 |
|  [16]   | `tests/src/docker.rs`                                     | `docker`         | `default`                 |
|  [17]   | `tests/src/document.rs`                                   | `document`       | `default`                 |
|  [18]   | `tests/src/environments.rs`                               | `document`       | `default`                 |
|  [19]   | `tests/src/executor.rs`                                   | `deployment`     | `default`                 |
|  [20]   | `tests/src/files.rs`                                      | `state`          | `default`                 |
|  [21]   | `tests/src/guest.rs`                                      | `docker`         | `default`                 |
|  [22]   | `tests/src/homes.rs`                                      | `plan`           | `default`                 |
|  [23]   | `tests/src/identity.rs`                                   | `document`       | `default`                 |
|  [24]   | `tests/src/instances.rs`                                  | `plan`           | `default`                 |
|  [25]   | `tests/src/keep.rs`                                       | `document`       | `default`                 |
|  [26]   | `tests/src/launchd.rs`                                    | `supervisor`     | `default`                 |
|  [27]   | `tests/src/local.rs`                                      | `document`       | `default`                 |
|  [28]   | `tests/src/machine.rs`                                    | `machine`        | `default`                 |
|  [29]   | `tests/src/members.rs`                                    | `document`       | `default`                 |
|  [30]   | `tests/src/parts.rs`                                      | `docker`         | `default`                 |
|  [31]   | `tests/src/placement.rs`                                  | `plan`           | `default`                 |
|  [32]   | `tests/src/plan.rs`                                       | `plan`           | `default`                 |
|  [33]   | `tests/src/probe.rs`                                      | `docker`         | `default`                 |
|  [34]   | `tests/src/proxy.rs`                                      | `shares`         | `default`                 |
|  [35]   | `tests/src/registry.rs`                                   | `image`          | `default`                 |
|  [36]   | `tests/src/resolver.rs`                                   | `plan`           | `default`                 |
|  [37]   | `tests/src/resources.rs`                                  | `codegen`        | `default`                 |
|  [38]   | `tests/src/routes.rs`                                     | `plan`           | `default`                 |
|  [39]   | `tests/src/secrets.rs`                                    | `plan`           | `default`                 |
|  [40]   | `tests/src/session.rs`                                    | `session`        | `default`                 |
|  [41]   | `tests/src/shares.rs`                                     | `shares`         | `default`                 |
|  [42]   | `tests/src/spellings.rs`                                  | `document`       | `default`                 |
|  [43]   | `tests/src/store.rs`                                      | `state`          | `default`                 |
|  [44]   | `tests/src/supervisor.rs`                                 | `supervisor`     | `default`                 |
|  [45]   | `tests/src/systemd.rs`                                    | `supervisor`     | `default`                 |
|  [46]   | `tests/src/tend.rs`                                       | `supervisor`     | `default`                 |
|  [47]   | `tests/src/users.rs`                                      | `shares`         | `default`                 |
|  [48]   | `tests/src/variables.rs`                                  | `plan`           | `default`                 |
|  [49]   | `tests/src/vendors.rs`                                    | `document`       | `default`                 |
|  [50]   | `tests/src/work.rs`                                       | `deployment`     | `default`                 |
|  [51]   | `tests/src/snapshots/*.snap` (131)                        | Each             | -                         |
|  [52]   | `tests/fixtures/definitions/`, `tsconfig.json`            | Shared           | -                         |
|  [53]   | `tests/fixtures/resources/`                               | -                | -                         |
|  [54]   | `tests/fixtures/bases/`, `tests/fixtures/store/`          | `image`, `state` | -                         |
|  [55]   | `live-tests/Cargo.toml`, `live-tests/tests/live.rs`       | -                | -                         |
|  [56]   | `live-tests/tests/support.rs`                             | `tests/support`  | -                         |
|  [57]   | `live-tests/tests/here.rs`                                | `docker`         | `default`                 |
|  [58]   | `live-tests/tests/here/answered.rs`                       | `docker`         | `default`                 |
|  [59]   | `live-tests/tests/here/unmanaged.rs`                      | `supervisor`     | `default`                 |
|  [60]   | `live-tests/tests/snapshot_equals_git.rs`                 | `image`          | `default`                 |
|  [61]   | `live-tests/tests/engine_binary_arrives.rs` and tree      | `cli`            | `default`                 |
|  [62]   | `live-tests/tests/registry_read_answers_a_pull.rs`        | `image`          | `default`, `account`      |
|  [63]   | `live-tests/tests/apply_brings_docker_to_local.rs`        | `deployment`     | `default`                 |
|  [64]   | `live-tests/tests/bases_build_an_app.rs` and tree         | `image`          | `default`                 |
|  [65]   | `live-tests/tests/database_share_holds_its_grants.rs`     | `shares`         | `default`                 |
|  [66]   | `live-tests/tests/docker_answers_at_the_named_version.rs` | `docker`         | `default`                 |
|  [67]   | `live-tests/tests/fixture_gives_each_test_a_database.rs`  | `session`        | `default`                 |
|  [68]   | `live-tests/tests/image_builds_over_grpc.rs`              | `image`          | `default`, `remote`       |
|  [69]   | `live-tests/tests/member_image_reaches_one_digest.rs`     | `image`          | `default`                 |
|  [70]   | `live-tests/tests/parts_start_under_up.rs`                | `deployment`     | `default`                 |
|  [71]   | `live-tests/tests/plan_sees_a_hand_change.rs`             | `docker`         | `default`                 |
|  [72]   | `live-tests/tests/postgres_image_holds_its_extensions.rs` | `image`          | `default`                 |
|  [73]   | `live-tests/tests/postgres_store_keeps_its_work.rs`       | `worker`         | `default`                 |
|  [74]   | `live-tests/tests/queue_share_sends_once.rs`              | `shares`         | `default`                 |
|  [75]   | `live-tests/tests/ready_holds_until_the_probe_passes.rs`  | `docker`         | `default`                 |
|  [76]   | `live-tests/tests/session_outlives_its_caller.rs`         | `session`        | `default`                 |
|  [77]   | `live-tests/tests/shares_of_valkey_and_seaweedfs.rs`      | `shares`         | `default`                 |
|  [78]   | `live-tests/tests/traffic_renews_a_deadline.rs`           | `docker`         | `default`                 |
|  [79]   | `live-tests/tests/up_serves_an_app.rs`                    | `deployment`     | `default`                 |
|  [80]   | `live-tests/tests/systemd_keeps_a_unit.rs` and tree       | `supervisor`     | `default`, its outer case |
|  [81]   | `live-tests/tests/launchd_keeps_a_job.rs`                 | `supervisor`     | `default`                 |
|  [82]   | `live-tests/tests/supervisor_carries_out_a_plan.rs`       | `supervisor`     | `default`                 |
|  [83]   | `live-tests/tests/tend_sweeps_this_computer.rs`           | `supervisor`     | `default`                 |
|  [84]   | `live-tests/tests/baseline_converges.rs`                  | `machine`        | `default`                 |
|  [85]   | `live-tests/tests/docker_installs_on_linux.rs`            | `docker`         | `default`, its outer case |
|  [86]   | `live-tests/tests/guest_starts_under_its_home.rs`         | `docker`         | `default`                 |
|  [87]   | `live-tests/tests/lima_alone_runs_docker.rs`              | `docker`         | `default`                 |
|  [88]   | `live-tests/tests/ssh_holds_a_bare_machine.rs`            | `ssh`            | `default`                 |
|  [89]   | `live-tests/tests/ssh_reaches_docker_on_a_machine.rs`     | `ssh`            | `remote`                  |
|  [90]   | `live-tests/tests/registry_reaches_a_machine.rs`          | `image`          | `remote`                  |
|  [91]   | `live-tests/tests/signed_pull_reaches_the_daemon.rs`      | `image`          | `account`                 |
|  [92]   | `live-tests/tests/store_locks_a_unit.rs`                  | `state`          | `account`                 |
|  [93]   | `live-tests/tests/plan_reads_the_secret_store.rs`         | `vendors`        | `account`                 |
|  [94]   | `crates/worker/tests/main.rs`                             | `worker`         | -                         |
|  [95]   | `crates/worker/tests/decisions.rs`                        | `worker`         | `default`                 |
|  [96]   | `crates/worker/tests/memory.rs`                           | `worker`         | `default`                 |
|  [97]   | `crates/worker/tests/messages.rs`, `messages/` (15)       | `worker`         | `default`                 |
|  [98]   | `crates/worker/tests/task.rs`                             | `worker`         | `default`                 |
|  [99]   | `xtask/tests/generated.rs`                                | `xtask`          | `default`                 |

Module of each file:
- `tests/Cargo.toml`, `tests/src/lib.rs` — Each suite's `Cargo.toml` and `main.rs`
- `tests/src/commands.rs` — Deleted, its `mod` lines join `main.rs`
- `tests/src/access.rs` — `access`
- `tests/src/apps.rs` — `apps`
- `tests/src/bases.rs` — `bases`
- `tests/src/bucket.rs` — `bucket`
- `tests/src/builders.rs` — `builders`
- `tests/src/catalog.rs` — `instances`
- `tests/src/commands/emit.rs` — `emit`; the fixture glob case to `codegen` `conformance`
- `tests/src/commands/exec.rs` — `exec`
- `tests/src/commands/plan.rs` — `plan`
- `tests/src/commands/session.rs` — `serve`, its one macOS case `serve::macos`
- `tests/src/commands/tend.rs` — `tend::macos`
- `tests/src/commands/unlock.rs` — `unlock`
- `tests/src/deadline.rs` — `deadline`
- `tests/src/docker.rs` — `body`; pull and signer cases to `image` `registry`
- `tests/src/document.rs` — `decode`
- `tests/src/environments.rs` — `environments`
- `tests/src/executor.rs` — `walk`
- `tests/src/files.rs` — `file`
- `tests/src/guest.rs` — `guest`
- `tests/src/homes.rs` — `homes`
- `tests/src/identity.rs` — `identity`
- `tests/src/instances.rs` — `instances`
- `tests/src/keep.rs` — `keep`
- `tests/src/launchd.rs` — `launchd`
- `tests/src/local.rs` — `local`
- `tests/src/machine.rs` — `baseline`
- `tests/src/members.rs` — `members`
- `tests/src/parts.rs` — `parts`
- `tests/src/placement.rs` — `placement`
- `tests/src/plan.rs` — `text`
- `tests/src/probe.rs` — `probe`
- `tests/src/proxy.rs` — `traefik`
- `tests/src/registry.rs` — `registry`
- `tests/src/resolver.rs` — `resolution`
- `tests/src/resources.rs` — `resources`
- `tests/src/routes.rs` — `routes`
- `tests/src/secrets.rs` — `secrets`
- `tests/src/session.rs` — `labels`
- `tests/src/shares.rs` — `postgres`
- `tests/src/spellings.rs` — `spellings`
- `tests/src/store.rs` — `record`
- `tests/src/supervisor.rs` — `plan`
- `tests/src/systemd.rs` — `systemd`
- `tests/src/tend.rs` — `tend`
- `tests/src/users.rs` — `valkey`, `seaweedfs`
- `tests/src/variables.rs` — `values`
- `tests/src/vendors.rs` — `vendors`
- `tests/src/work.rs` — `work`
- `tests/src/snapshots/*.snap` (131) — `snapshots/` of the suite its case joins: `bases-*` `image`, `guest-file` `docker`, `launchd-*` and `systemd-*` `supervisor`, `plan-*` `plan`, `proxy-buckets` `shares`, `proxy-fronts` `docker`, and the 100 app-file snapshots `resources.rs` writes (`<case>-<app>-<language>`) `codegen`
- `tests/fixtures/definitions/`, `tsconfig.json` — Stays at `tests/fixtures`, read by `codegen` and `document`, built by `tsc --build tests/fixtures`
- `tests/fixtures/resources/` — Deleted: app files are `codegen` snapshots
- `tests/fixtures/bases/`, `tests/fixtures/store/` — `fixtures/bases`, `fixtures/store`
- `live-tests/Cargo.toml`, `live-tests/tests/live.rs` — Deleted with the package
- `live-tests/tests/support.rs` — `zirbana-testing` and `zirbana-testing-engine`
- `live-tests/tests/here.rs` — `endpoint` 3, `guest` 3
- `live-tests/tests/here/answered.rs` — `probe`
- `live-tests/tests/here/unmanaged.rs` — `unmanaged::macos`
- `live-tests/tests/snapshot_equals_git.rs` — `snapshot`
- `live-tests/tests/engine_binary_arrives.rs` and tree — `packages`, `packages::docker`; tree to `fixtures/packages`
- `live-tests/tests/registry_read_answers_a_pull.rs` — `registry`, `registry::docker`, `registry::account`
- `live-tests/tests/apply_brings_docker_to_local.rs` — `apply::docker`
- `live-tests/tests/bases_build_an_app.rs` and tree — `bases::docker`; tree to `fixtures/bases`
- `live-tests/tests/database_share_holds_its_grants.rs` — `postgres::docker`
- `live-tests/tests/docker_answers_at_the_named_version.rs` — `endpoint::docker`
- `live-tests/tests/fixture_gives_each_test_a_database.rs` — `fixtures::docker`
- `live-tests/tests/image_builds_over_grpc.rs` — `solve::docker`, `solve::remote`
- `live-tests/tests/member_image_reaches_one_digest.rs` — `member::docker`
- `live-tests/tests/parts_start_under_up.rs` — `parts::docker`
- `live-tests/tests/plan_sees_a_hand_change.rs` — `observation::docker`
- `live-tests/tests/postgres_image_holds_its_extensions.rs` — `member::docker`
- `live-tests/tests/postgres_store_keeps_its_work.rs` — `postgres::docker`, `mod postgres` under `#[cfg(feature = "postgres")]`
- `live-tests/tests/queue_share_sends_once.rs` — `queue::docker`
- `live-tests/tests/ready_holds_until_the_probe_passes.rs` — `probe::docker`
- `live-tests/tests/session_outlives_its_caller.rs` — `reaping::docker`
- `live-tests/tests/shares_of_valkey_and_seaweedfs.rs` — `valkey::docker`, `seaweedfs::docker`
- `live-tests/tests/traffic_renews_a_deadline.rs` — `deadline::docker`
- `live-tests/tests/up_serves_an_app.rs` — `up::docker`
- `live-tests/tests/systemd_keeps_a_unit.rs` and tree — `systemd::docker`, `systemd::inside`; tree to `fixtures/systemd`
- `live-tests/tests/launchd_keeps_a_job.rs` — `launchd::macos`
- `live-tests/tests/supervisor_carries_out_a_plan.rs` — `launchd::macos`
- `live-tests/tests/tend_sweeps_this_computer.rs` — `tend::macos::docker`
- `live-tests/tests/baseline_converges.rs` — `baseline::lima`
- `live-tests/tests/docker_installs_on_linux.rs` — `access::lima`, `access::inside`
- `live-tests/tests/guest_starts_under_its_home.rs` — `guest::lima`
- `live-tests/tests/lima_alone_runs_docker.rs` — `guest::lima`
- `live-tests/tests/ssh_holds_a_bare_machine.rs` — `connection::lima`
- `live-tests/tests/ssh_reaches_docker_on_a_machine.rs` — `connection::remote`
- `live-tests/tests/registry_reaches_a_machine.rs` — `registry::remote`
- `live-tests/tests/signed_pull_reaches_the_daemon.rs` — `registry::account`
- `live-tests/tests/store_locks_a_unit.rs` — `bucket::account`
- `live-tests/tests/plan_reads_the_secret_store.rs` — `secrets::account`
- `crates/worker/tests/main.rs` — `main.rs`
- `crates/worker/tests/decisions.rs` — `decisions`
- `crates/worker/tests/memory.rs` — `memory`
- `crates/worker/tests/messages.rs`, `messages/` (15) — `messages`, `fixtures/messages`
- `crates/worker/tests/task.rs` — `task`
- `xtask/tests/generated.rs` — Kept in place

## [06]-[WORKER_CORE]

### [06.1]-[DECISION]

Worker keeps PostgreSQL as its one durable store and its own PostgreSQL I/O, moves every decision into one sans-I/O machine its driver task runs, fences every mutation by a per-delivery token and an unexpired deadline, batches independent mutations through set-based SQL returning one outcome per row, owns its migrations, installer, and mover, and keeps `serde` messages whose description `codegen` generates for every language.

### [06.2]-[FORM]

- Decisions form one machine, `now` always a value:
  - Events in: `Tick { now, wall }`, `Asked { slots }`, `Completed { complete }`, `Called { call }`, `Answered { result }`, `ShutdownAsked`
  - Commands out: `Lease { count }`, `Renew { leases }`, `Settle { ends }`, `Fire { slot }`, `Journal { call }`, `Answer`, `Wait { until }`
  - `task.rs` is the driver that runs each command and feeds its answer back
- One lease identity type `{ id, delivery, attempt }`, the `Lease` of `messages.rs`, replaces the `(String, String)` and `(String, String, u64)` tuples, and a cancel names its delivery
- Fenced mutations require a non-null delivery token and an unexpired deadline, stated as schema invariants, so no null comparison decides a fence
- Batched renewals and completions run as conditional set-based statements over `unnest` with `FOR UPDATE SKIP LOCKED` and a bounded `SET LOCAL lock_timeout`, returning `Applied`, `Busy`, or `Lost` per delivery:
  - Handler's open `zirbana.step` transaction stalls no other lease, and one lapsed lease rolls back no sibling (River's completer)
- Renewals take priority over other store calls when their deadline nears
- Polls reserve capacity before leasing, counting requests, buffered deliveries, and active handlers
  - Zero-capacity polls still receive cancellation and shutdown, and capacity returns when a handler settles (Temporal's poll buffer)
- Dropped polls close their receiver, then take any pending message (`tokio` `oneshot.rs:888-896`)
- Store-authoritative lease expiry covers running and buffered deliveries
  - Lost leases end their delivery's authority, and later context calls on it fail
- Durable steps record each operation's identity at first call, waits included, with pending and completed outcomes explicit
  - Completion consumes the whole earlier journal, and a run binds to its code version, so divergent replay fails (Restate `journal.rs:821-861`)
- Stream groups keep the group lease for cursor ownership and issue a fresh delivery token per entry attempt:
  - Acknowledge, park, and retry check group lease, position, delivery, and deadline
  - Park and advance commit together
  - Retention gaps are reported
- Transfers fingerprint the whole send record (destination, operation identity, normalized values) with PostgreSQL's digest:
  - Conflicts are never retired as delivered
  - Restore suspends transfer until receipt positions reconcile
- Transactional sends and checkpoints are one SQL function contract run on the application's own connection and transaction:
  - Language wrappers are generated from it
  - Pooled sends commit on their own
- Schedules key each occurrence by schedule identity and UTC instant
- Waits measure on monotonic time, calendar slots resample wall time, and the 400-year cron shift goes
- Admission and batch sizes are bounded by whole message cost
- Messages take DESIGN 11.3's names (Poll, Work, Cancel, Shutdown, Send, Stop, Step, Sleep, Wait, Emit, Key):
  - Messages derive `serde` with `Box<RawValue>` payloads and `MapPreventDuplicates` headers
  - Messages derive `JsonSchema` behind the optional dependency's own `schemars` feature, which `xtask` turns on for `codegen`
- Language bindings suspend and cancel through each language's structured cancellation, never through a promise left pending:
  - Handlers unwind and release resources
- SQLSTATE decodes once into a typed code, `ZW001` to `ZW005` and the transient classes as variants
- Migrations are SQLx `migrate!` scripts under one worker-owned installer on a direct connection, never through transaction-mode PgBouncer
  - Engine's installer calls it, and workers accept every schema at or past their minimum that serves their core, checked again at reconnect
- One independently written case list runs over `memory()` and PostgreSQL (duroxide `provider_validation`):
  - Memory store holds the same deliveries, deadlines, and fences
  - PostgreSQL-only cases cover transactions, recovery, and migration

### [06.3]-[CODE]

- `migrations/`, which replaced `src/postgres.sql` — Keep relations; rebuild fences, batch calls, step journal, stream deliveries, transfer fingerprints, schedule keys
- `src/decisions.rs` — Rebuild as the machine; delete `renewals` and the 400-year shift
- `src/task.rs` — Rebuild as the driver; close-then-take on dropped polls, keep the clock
- `src/{messages,error,memory}.rs` — Rebuild to DESIGN 11.3 and 11.8, the memory store with real leases
- `src/postgres.rs` installer, which `drivers/src/share/postgres.rs` now calls — One installer over SQLx's migrator with the schema-version range, called by `shares`
- `src/lib.rs` re-exports of `croner` and `jiff` — Delete

### [06.4]-[RISKS]

- Open handler transaction stalls renewals
  - Trial: Handler holds `zirbana.step` longer than a whole lease while 50 leases renew: none lapses, its own reads `Busy`
- Lapsed lease aborts a batch
  - Trial: One lapsed delivery among 50 completions: 49 `Applied`, one `Lost`
- Replay diverges unseen
  - Trial: Step order changed between runs fails the run naming the first differing operation
- Migration stops running workers
  - Trial: Workers of version N run while N+1's migration applies, and a worker below the minimum refuses
- Bindings leak an abandoned handler
  - Trial: Repeated suspension, cancellation, and shutdown through the Node, Python, and .NET bindings release every resource

## [07]-[TOOLING]

### [07.1]-[DECISION]

Tools enter where each replaces hand code a crate, generator, spec, or compiler states, and leave where the foundations above remove their reader; every addition is proven on the resolved feature graph and both musl links, not on its manifest.

### [07.2]-[ENTER]

- `aws-sdk-cloudcontrol` and the AWS crates the matrix names — CloudFormation lifecycle by hand
- `aws-sdk-s3`, `aws-sdk-iam` — `rusty-s3` and the hand S3 transport and XML of `bucket.rs` and `seaweedfs.rs`
- `google-cloud-*` crates the matrix names — Google calls by hand
- `azure_identity` — Azure tokens by hand
- `kube`, `k8s-openapi` — `cluster` driver ARCHITECTURE 02.2 names and no crate holds
- `resend-rs`, `rustls-tls`, defaults off — Resend client by hand
- `openapi-generator`, with its JVM, pinned in `.config/mise.toml` — `drivers/src/secrets.rs`, `providers/src/digitalocean.rs` lists, every OpenAPI vendor client
- Redocly CLI, pinned in the pnpm workspace — Operation selection, unused-component pruning, and multi-file bundling by hand
- `protoc`, pinned in `.config/mise.toml`, and `prost-reflect` with defaults off — Google proto annotations read by hand
- `json-patch` — Spec corrections edited into vendor files by hand
- `reqwest`, defaults off, `rustls` with `aws-lc-rs` — `drivers/src/fetch.rs`'s redirect loop, `store/src/exchange.rs`
- `governor` — Per-account vendor rate limits by hand
- `plist` — `planner/src/supervisor/launchd.rs:109-221` XML escaping and property-list parsing
- SQLx `migrate` feature — Hand installers of the worker and the engine
- `glob` feature of `insta` — Hand loop over fixture cases

TypeScript configuration stays resolved by `codegen`'s own `extends`, specifier, and `exports` resolution over `jsonc-parser`. A trial of 2026-11-29 refuted `tsc --showConfig`: typescript-go's `internal/execute/tsc.go` reports no configuration error in that mode, so invalid JSON, a numeric `rootDir`, a missing base, and a circular chain exit 0 with the faulty part dropped, and a solution with `"files": []` prints without its empty `files` and places the file wrongly. The hand resolution gives every placement row and every refusal correctly, agreeing with the compiler on each valid case.

### [07.3]-[LEAVE]

| [INDEX] | [TOOL]                                                   | [WHY]                                                           |
| :-----: | :------------------------------------------------------- | :-------------------------------------------------------------- |
|  [01]   | `rusty-s3`, `instant-xml`, `md-5`                        | `aws-sdk-s3` and `aws-sdk-iam` sign, parse, and check each call |
|  [02]   | `hyper-rustls` in Zirbana's own manifests                | `reqwest` serves every fetch                                    |
|  [03]   | `tonic-prost-build` for Zirbana's own protocols          | No protocol of Zirbana's own enters                             |
|  [04]   | OpenTofu, `tofu` fetch rows, Terraform JSON writer plans | Owner decision                                                  |

Refused, never entering: `facet` and its crates, a `zirbana-describe` derive, `typify`, `protox`, `oxc_resolver`, `libtest-mimic`, `reqwest-middleware`, and Speakeasy extensions as lifecycle data (section [09]).

### [07.4]-[WORKSPACE]

- `.cargo/config.toml` drops `fine-grain-locking = true`, as cargo#17508 deadlocked concurrent builds
- `[profile.dist]` adds `overflow-checks = true`
- `rust-toolchain.toml` adds `rust-docs-json` and `llvm-tools`
- Library manifests add `bench = false`
- `deny.toml` gains the `time` wrappers and `skip` rows of section [02.2], its `base64@0.23` skip becoming a `base64@0.22` one, keeps `miette` and `simd-json` banned, and drops the `reqwest` ban

### [07.5]-[RISKS]

- JVM, Redocly, and `protoc` break the gate's one setup
  - Trial: `mise run gate` on a fresh clone of this Mac and of CI
- `plist` decodes a launchd value unlike launchd
  - Trial: Every property list Zirbana writes, loaded by `launchctl bootstrap` and read back

## [08]-[GAPS]

First-release scope holds areas no foundation above decides, each settled in its DESIGN subject file and attacked by the same adversary pair before its crates exist: identity, regions and residency, compute beyond containers and machines, the remaining stores, gateways, delivery, relay and the integrations runtime, observation, hardening, and data movement.

Crate homes the areas take, so no subject file adds a crate the tree lacks:
- Relay: `crates/integrations/relay`, read by `cli` alone and run as `zirbana relay` from the engine copy each machine holds:
  - Daemon under `'machine'` and a workload under `'cluster'` that `deployment` renders from the resolved backend with no edge to it
- Gateways: `crates/integrations/gateway`, read by `cli` alone and run as `zirbana gateway`, rendered by `deployment` as the relay is
- Delivery: no crate of its own:
  - `codegen` writes the consumer's CI workflow and its lock
  - Releases are operations of `deployment`'s graph (`Gate`, `Cutover` with the drain of long-lived connections, rollback to a release `state` records)
  - Drift is the workflow's scheduled `plan`

## [09]-[ADJUDICATION]

Findings both adversaries made, applied above:

| [INDEX] | [FINDING]                                                                                                           | [APPLIED_IN] |
| :-----: | :------------------------------------------------------------------------------------------------------------------ | :----------: |
|  [01]   | `facet` refused: map keys repeat silently, `facet-json-schema` drops tags and `$defs`, defaults and `Id<KIND>` fail |     [03]     |
|  [02]   | `serde` stays the one JSON stack, `schemars` the editors' schema, `nutype` and `tagged.rs` kept                     |     [03]     |
|  [03]   | Decode stops at the first malformed value; checks accumulate                                                        |     [03]     |
|  [04]   | Pure versus I/O boundary held by the compiler, checked transitively                                                 |     [04]     |
|  [05]   | `model` refused as broad                                                                                            |     [04]     |
|  [06]   | `compute` and `hosts` categories; `fetch` refused                                                                   |     [04]     |
|  [07]   | `zirbana-cli` private with binary `zirbana`, thin over library crates                                               |     [04]     |
|  [08]   | Closed `Kind` with bodies in `plan` forms a cycle                                                                   |     [04]     |
|  [09]   | Plan basis per address, never per endpoint; account locked only when it changes                                     |     [01]     |
|  [10]   | Journal entries by generation, recovery reading the current serial alone                                            |     [01]     |
|  [11]   | Re-render at apply never escalates to a replacement or destructive act                                              |     [01]     |
|  [12]   | Ownership of untaggable singletons read at `plan`, never `check`                                                    |     [01]     |
|  [13]   | `typify` refused; CloudFormation schemas decoded directly                                                           |     [02]     |
|  [14]   | Compute Engine lifecycle in Rust, its protos holding no field behavior                                              |     [02]     |
|  [15]   | Matrix as generation input apart from compiled code                                                                 |     [02]     |
|  [16]   | `time` wrappers listed from the resolved graph                                                                      |  [02], [07]  |
|  [17]   | `oxc_resolver` refused: unconditional `simd-json`, no `rootDir`                                                     |     [07]     |
|  [18]   | `rstest` kept, `libtest-mimic` not everywhere                                                                       |     [05]     |
|  [19]   | Real-system cases in their crate's suite under need modules, selected by profiles                                   |     [05]     |
|  [20]   | Unreferenced snapshot check over suites that run whole                                                              |     [05]     |
|  [21]   | Metrics counts deleted, closure rule moved into `xtask check`                                                       |  [04], [05]  |
|  [22]   | Worker suite stable, engine-free, both feature sets                                                                 |     [05]     |
|  [23]   | Worker messages on `serde`; batched SQL with per-row outcomes, no aborting batch                                    |     [06]     |
|  [24]   | Workspace settings of Rasm's standard: locking, `overflow-checks`, toolchain components                             |     [07]     |

Disagreements, decided:
- Description derive, point [01]:
  - Codex: `schemars` projection, typed roles at fields
  - Antigravity: `zirbana-describe` over `serde_derive_internals`
  - Decision: Codex
  - Evidence: `schemars_derive-1.2.3` already builds its AST from `serde_derive_internals` 0.30.0; probe showed defaults, renames, tags, field roles in process
- Shared value crate, point [02]:
  - Codex: Delete, distribute
  - Antigravity: `values`
  - Decision: Codex, contents into `document`
  - Evidence: `values` holds identities, measures, keep, refusals, codecs, the `types` objection again; every consumer takes it with `document`
- `catalog`, vendor options, point [03]:
  - Codex: Into `document`
  - Antigravity: Separate crates under `declaration`
  - Decision: Codex
  - Evidence: Rasm [04]: crates every consumer takes together are one; no consumer takes them without `document`
- Generator crate name, point [04]:
  - Codex: `codegen`
  - Antigravity: `generation`
  - Decision: `codegen`
  - Evidence: Pulumi `pkg/codegen`, Dagger `cmd/codegen`; `generation` names state generations in this workspace
- Consumer-facing category, point [05]:
  - Codex: `interface` with `session`, `cli`
  - Antigravity: `declaration`, `cli` and `worker` at `crates/`
  - Decision: Codex
  - Evidence: Rasm [03]: a folder holds categories or packages, never both; SHAPE 01 planes group the four
- Resolution, point [06]:
  - Codex: Folded into `plan`
  - Antigravity: Separate pure crate
  - Decision: Codex
  - Evidence: Both close over `document` alone, so no closure is saved; Rasm [04] refuses a split for size
- System bodies and walk, point [07]:
  - Codex: Typed contracts in `plan`, walk in `deployment`
  - Antigravity: Trait in `plan`, systems implement, walk in `plan`
  - Decision: Unit `Kind` in `plan`, bodies in systems, walk in `deployment`
  - Evidence: Rasm [13]: each concept whole on one side; walk in `plan` cycles with `state`; Kubernetes dry-run is an observation, so no trait
- Share procedures, point [08]:
  - Codex: `reconciliation/parts`
  - Antigravity: `integration/shares`
  - Decision: `reconciliation/shares`
  - Evidence: DESIGN 1121, 1190 name the share procedure; `parts` is broad over one kind; integrations are vendors
- Bucket bootstrap, point [09]:
  - Codex: Stable identity, no exemption
  - Antigravity: `state`'s own call or a layer above
  - Decision: `deployment`, no exemption
  - Evidence: `state` opening a handed bucket breaks the `state`-`vendors` cycle
- HTTP layer, point [10]:
  - Codex: `reqwest` at each owner, no crate
  - Antigravity: `http` crate over `hyper` with retries
  - Decision: Codex
  - Evidence: CLAUDE.md refuses wrappers; Google, Resend, and generated clients bring `reqwest`; one retry owner per operation
- Worker category, point [11]:
  - Codex: `background-work/{worker,worker-c}`
  - Antigravity: `crates/worker`, `crates/worker-c`
  - Decision: Codex
  - Evidence: Rasm [03] forbids packages beside categories; ARCHITECTURE states `worker-c` for any C caller
- Spec selection, point [12]:
  - Codex: Redocly `filter-in`, `bundle`
  - Antigravity: Generator `FILTER`, pre-bundled specs
  - Decision: Codex
  - Evidence: `FILTER` marks operations internal while models keep the whole component graph; Redocly bundles ARM's `$ref`s too
- Lifecycle of OpenAPI vendors, point [13]:
  - Codex: Typed Rust per kind
  - Antigravity: Speakeasy extensions added by patch
  - Decision: Codex
  - Evidence: Speakeasy documents the extensions for Terraform provider generation; owner refuses Terraform's ecosystem
- Proto descriptors, point [14]:
  - Codex: Official `protoc`, `prost-reflect`
  - Antigravity: `protox` in `xtask`, `miette` wrapped
  - Decision: Codex
  - Evidence: `protox` 0.10.0 needs `miette` outright; `prost-reflect` 0.16.5 holds it optional; librarian pins `protoc`
- Generator in the gate, point [15]:
  - Codex: Regenerate and compare
  - Antigravity: Hash stamp, no JVM in the gate
  - Decision: Codex
  - Evidence: One mechanism per concern; `xtask check` regenerates `codegen` output already; mise pins dotnet and node the same way
- Generated client library, point [16]:
  - Codex: `reqwest`, templates customized
  - Antigravity: `library=hyper` preferred
  - Decision: Codex
  - Evidence: `reqwest` is in the binary through Google and Resend either way
- Resend client, point [17]:
  - Codex: Official SDKs first
  - Antigravity: Generate from `resend-openapi`
  - Decision: `resend-rs`
  - Evidence: crates.io lists `resend/resend-rust`; owner order puts the official SDK before a spec
- S3 client, point [18]:
  - Codex: `aws-sdk-s3`
  - Antigravity: `rusty-s3`
  - Decision: Codex
  - Evidence: `rusty-s3` is sans-I/O and Zirbana hand-writes transport and XML around it; R2 documents the AWS SDK
- TypeScript configuration, point [19]:
  - Codex: `jsonc-parser` and hand resolution
  - Antigravity: `tsc --showConfig`
  - Decision: Codex
  - Evidence: Trial: `--showConfig` reports no configuration error and drops an empty `files`; the hand form gets every placement and refusal row right
- Acceptance package, point [20]:
  - Codex: `tests/acceptance`, native target
  - Antigravity: `tests/live`, `libtest-mimic`
  - Decision: Neither: no package apart
  - Evidence: Owner instruction of 2026-11-29; section [05.5] finds no reason a package rests on
- Cross-language fixtures, point [21]:
  - Codex: All four languages required
  - Antigravity: `libtest-mimic` over the corpus
  - Decision: `insta::glob!`, all four required
  - Evidence: `insta-1.49.0/src/glob.rs` walks at run time and counts failures; `rstest` `#[files]` misses new files (STANDARD 03)
- Profile names, point [22]:
  - Codex: Host and cloud, unnamed
  - Antigravity: `live-local`, `live-cloud`
  - Decision: `remote`, `account`, `hosted-mac`
  - Evidence: Need words of section [05.3]; one runner image lacks Docker and Lima
- Missing prerequisite, point [23]:
  - Codex: Fails the selected run
  - Antigravity: Fails, but vendor tokens filter cases
  - Decision: Codex
  - Evidence: Filtering by token presence is Aspire's silent skip (`test-architecture.md` 191)
- Shared database server, point [24]:
  - Codex: Outside test processes
  - Antigravity: Per binary
  - Decision: Nextest setup script
  - Evidence: Probe: nextest 0.9.152 setup script exported a value to a test through `NEXTEST_ENV`
- Worker migrations, point [25]:
  - Codex: SQLx migrator
  - Antigravity: Hand scripts, minimum version
  - Decision: SQLx migrator, minimum version kept
  - Evidence: `migrator.rs:158-183` holds order, checksums, advisory lock; rolling deploys need the version range
- Worker message description, point [26]:
  - Codex: `xtask` supplies metadata
  - Antigravity: `Describe` behind a feature
  - Decision: `JsonSchema` behind the `schemars` feature
  - Evidence: Decision [01]; Cargo names an optional dependency's feature by the dependency
- Live records stored, point [27]:
  - Codex: Last-applied fields stored
  - Antigravity: Silent
  - Decision: Codex
  - Evidence: DESIGN 3435-3442: a copied label proves no equal configuration
- Kubernetes placement, point [28]:
  - Codex: Kubernetes schedules, engine observes
  - Antigravity: Same requirements, capacity tables
  - Decision: Both
  - Evidence: Spread constraints bound feasibility and fix no node

Review of the governing documents, 2026-11-29, one Codex and one Antigravity reader: findings both made are applied in place, and points one raised or they split on are decided here:
- Acceptance package, point [01]:
  - Codex: `tests/acceptance` restored
  - Antigravity: Need modules and profiles
  - Decision: Need modules and profiles
  - Evidence: Owner ruling: one mirrored suite per crate, no separate test package, a missing prerequisite fails
- Test support, point [02]:
  - Codex: Each suite owns its artifact edge
  - Antigravity: Split or feature
  - Decision: Split by toolchain: `zirbana-testing`, `zirbana-testing-engine`
  - Evidence: The artifact edge (`Cargo.toml:20`, `bindeps`) builds the nightly engine under whatever `rustc` runs
- Platform cases, point [03]:
  - Codex: Silent
  - Antigravity: Apart from snapshot cases
  - Decision: `macos` modules, `#[cfg]` on `mod` lines alone
  - Evidence: `launchd-*.snap` cases sit beside macOS cases in `launchd`, and Linux runs `--unreferenced reject`
- Engine folder layout, point [04]:
  - Codex: Home as values, each system its paths
  - Antigravity: `plan` or `document`
  - Decision: `plan`
  - Evidence: `folder.rs` is pure and read by five systems; one layout enum keeps it whole
- `tend`, point [05]:
  - Codex: Each system's part, composed in `deployment`
  - Antigravity: `deployment`
  - Decision: Codex
  - Evidence: `tend.rs:25-175` reads Docker objects, daemons, logs, snapshots, and roots
- Host words, point [06]:
  - Codex: `Scope`, `Supervisor` in `document`, `Os` in `plan`
  - Antigravity: Each in `document`
  - Decision: Antigravity
  - Evidence: `ssh` reads `Scope` and `docker` reads `Os`, and neither reads `plan` for a word
- App file effects, point [07]:
  - Codex: `deployment`, reading `codegen`
  - Antigravity: `deployment` or `cli`
  - Decision: Codex
  - Evidence: `cli` stays a thin entry, and `deployment` composes every other effect
- Reach of `shares`, point [08]:
  - Codex: Reads `docker`, a Kubernetes route
  - Antigravity: Reads `docker`, `ssh`, `worker`
  - Decision: Reads `worker` alone
  - Evidence: `traefik.rs` and `postgres.rs` use Docker to read, write, and signal a file, a `docker` kind; one opener per endpoint
- Pinned downloads, point [09]:
  - Codex: `docker` owns Lima, `machine` its baseline
  - Antigravity: `hyper` kept over streams
  - Decision: Both
  - Evidence: `guest.rs:52-53` and `access.rs:39` fetch for `docker`; `supervisor.rs:76` and `registry.rs:77` speak HTTP over a stream
- Name `relay`, point [10]:
  - Codex: Silent
  - Antigravity: Fails `writing:names`
  - Decision: Kept
  - Evidence: Refused names are product identities; a relay is the field's part (SMTP and webhook relays), and BRIEF names it
- Edges of `relay`, point [11]:
  - Codex: Its client and SDK edges
  - Antigravity: Clients and `worker`
  - Decision: `document`, `worker`, clients, official SDKs; `cli` alone reads it
  - Evidence: It runs as `zirbana relay` from the engine copy a machine already holds, so it ships as no second artifact
- Generated clients and gate, point [12]:
  - Codex: Silent
  - Antigravity: Excluded, or every template
  - Decision: Generator layout, own `[lints]`, `rustfmt` at generation, `dylint --exclude`
  - Evidence: Trial: module names fail `non_snake_case`; the `rust` target fixes `src/`
- Description defaults, point [13]:
  - Codex: Silent
  - Antigravity: `Serialize` on defaulted types
  - Decision: Antigravity
  - Evidence: `schema_exprs.rs:714`, `_private/mod.rs:183-197`
- Builder modules, point [14]:
  - Codex: Silent
  - Antigravity: Typed value, or the payload's module
  - Decision: Typed `Module` value
  - Evidence: `module_path!()` in an attribute expands in its enum's module, and a module path is text
- Key links, point [15]:
  - Codex: Silent
  - Antigravity: Typed reference to a field
  - Decision: One `KeySet` enum at both ends
  - Evidence: `Role::Key("needs")` and `Role::Key("settings")` name fields of the app as text
- Graph enum name, point [16]:
  - Codex: `ResourceKind`
  - Antigravity: Disambiguated
  - Decision: `ResourceKind`, and `StateUnit` beside it
  - Evidence: `types/src/identity.rs:26` holds `Kind`; `catalog/src/lib.rs:127` and systemd hold `Unit`
- Category `compute`, point [17]:
  - Codex: Overlaps `hosts`
  - Antigravity: Silent
  - Decision: `containers`
  - Evidence: BRIEF's Compute lists machines and daemons, which sit in `hosts`
- State bootstrap, point [18]:
  - Codex: Separate store, independent inputs
  - Antigravity: Silent
  - Decision: Inputs from the run's environment, bucket at the hosted form `forms` names
  - Evidence: `slots.rs:69-74` refuses machines with no hosted object form; a store credential inside the store cycles
- Journal recovery, point [19]:
  - Codex: Entry ids, `Unresolved`, takeover, read claims
  - Antigravity: Silent
  - Decision: Codex
  - Evidence: Stops between write and acceptance, recorded `Unresolved` outcomes, and expired leases each left a call unrecovered
- Kubernetes observation, point [20]:
  - Codex: Live object, dry-run as render
  - Antigravity: Silent
  - Decision: Codex
  - Evidence: Dry-runs answer the object as it would be stored, never as it is
- Size tables and action pins, point [21]:
  - Codex: `vendors` binary run by `bump`
  - Antigravity: Silent
  - Decision: Codex, its binary `bump`
  - Evidence: Cargo builds every dependency of `xtask` whatever subcommand runs
- Rust definition, point [22]:
  - Codex: One entry point
  - Antigravity: Row in the table
  - Decision: `cargo run --example backend`
  - Evidence: Probe: Cargo 1.100.1 refuses a script without `-Zscript`; an example reads development dependencies from a virtual root
- MCP, point [23]:
  - Codex: In `cli`
  - Antigravity: Silent
  - Decision: Codex
  - Evidence: MCP revision 2026-07-28 answers each request alone, and `session` holds fixture connections
- `--locked` through insta, point [24]:
  - Codex: Forwarded
  - Antigravity: Silent
  - Decision: Refused
  - Evidence: Probe: `cargo insta test -- --locked` reached nextest as a test-binary argument and failed
- Musl links in the gate, point [25]:
  - Codex: Built each run
  - Antigravity: Silent
  - Decision: Refused
  - Evidence: Release builds link each platform, and the trial linked both targets; the gate's check holds type and target faults
- Options a form lacks, point [26]:
  - Codex: Category-wide options
  - Antigravity: Silent
  - Decision: Codex, by the owner's later rule
  - Evidence: BRIEF [10] makes a field one form refuses a gap of that form, which a form closes before it is supported
- Deferred observations, point [27]:
  - Codex: Conditional operations
  - Antigravity: Silent
  - Decision: Refused
  - Evidence: Endpoints not yet made hold nothing: its resources plan as `Create` over `Unknown` inputs under the re-render rule
- Root `pub use`, error enum, point [28]:
  - Codex: Removed
  - Antigravity: Silent
  - Decision: Refused
  - Evidence: Crates' own items at their root forward no crate
- Product words, point [29]:
  - Codex: `Keep`, `Refusal`, part, member, Observation
  - Antigravity: Silent
  - Decision: Refused here
  - Evidence: Consumers' words belong to BRIEF and SHAPE

Owner question: none remains. Every disagreement above was decided by a source read, a probe, or an owner ruling, and no choice left shapes the product beyond the owner decisions of section [10].

## [10]-[OWNER_DECISIONS]

| [INDEX] | [DATE]     | [FOUNDATION] |
| :-----: | :--------- | :----------: |
|  [01]   | 2026-11-29 |     All      |
|  [02]   | 2026-11-29 |     [02]     |
|  [03]   | 2026-11-29 |     [02]     |
|  [04]   | 2026-11-29 |     All      |
|  [05]   | 2026-11-29 |     [05]     |

Words of each decision:
- Decision [01]: Every doc and code file is rebuilt now to the proper design
  - Peers mined, never plugged
  - Runtimes run as themselves
  - One form per choice
  - Tests cut to real ones
- Decision [02]: Zirbana replaces OpenTofu, Pulumi, Alchemy, and Aspire
  - It runs none of their code and depends on no Terraform provider
  - Vendor integration is its own core work in Rust
- Decision [03]: Clients from the official Rust SDK, else a real generator over the vendor's spec, else a typed decode
  - Lifecycle in the core graph
  - Scope by the capability matrix
- Decision [04]: First release holds the whole scope
- Decision [05]: No test split into live and normal: every case sits in its crate's suite, and profiles select by need
