# [FOUNDATIONS]

Seven foundations of Zirbana's ground-up rebuild, proposed on 2026-11-29, attacked by one Codex and one Antigravity adversary, and decided by an Opus adjudicator on 2026-11-29. Each foundation states its decision, its form exactly, what current code it keeps, rewrites, or deletes, and each risk with the trial that proves it. Findings both adversaries made are applied; disagreements are decided in section [09] with the evidence that decided each. Crate facts were read from crate sources under `~/.cargo/registry/src` and crates.io metadata on 2026-11-29, and three probes ran (schemars 1.2.3 output, nextest 0.9.152 setup scripts, insta 1.49.0 `glob!`); a line marked inferred rests on reading, not on a run.

## [01]-[CORE_MODEL]

### [01.1]-[DECISION]

Every change the engine makes, to Docker, a supervisor, a machine, a share inside a part, a cluster, or a vendor, is an operation of one graph: resources with a logical address apart from their physical identity, observed records read each plan, a minimal stored record per resource, a pure diff into ordered operations with a cause each, a walk under a bound per endpoint, and a journal per unit whose manifest accepts each entry.

### [01.2]-[FORM]

Identities:

| [INDEX] | [NAME]                           | [IS]                                                                                                    | [SOURCE]                                   |
| :-----: | :------------------------------- | :------------------------------------------------------------------------------------------------------ | :----------------------------------------- |
|  [01]   | `Address`                        | `{ unit, kind, name }`, logical identity across plan, journal, print, and lock, apart from placement    | OpenTofu `internal/addrs`                  |
|  [02]   | `ResourceKind`                   | Closed unit enum in `plan` of every object kind, vendor kinds included, each served by one system crate | Kubernetes `kind`                          |
|  [03]   | `PhysicalId`                     | Native identity a system returned (container ID, Droplet ID, ARN, Kubernetes UID), recorded per address | Compose `ResourceID`, Pulumi `ID`          |
|  [04]   | `OperationId`                    | Ordinal newtype of one executable operation inside its plan, `Copy` for `petgraph`'s `DiGraphMap`       | Compose `PlanNode` ID (`plan.go:123-168`)  |
|  [05]   | `StateUnit`, `Lineage`, `Serial` | Unit of state, its identity drawn once, and a count raised at each checkpoint                           | OpenTofu `internal/states`                 |
|  [06]   | `Endpoint`                       | Where an operation runs: this computer, a Lima guest, a machine, a cluster, a vendor account and region | DESIGN 17.1, replacing `Reach`, `On`, `At` |

Replacements keep both physical identities of one address until the old one retires, so a crash between create and delete leaves two recorded objects, never an unrecorded one.

Operations:
- `Operation { id, address, act, cause, after, scope }`: `after` lists the operations it waits on, `scope` the approved mutation scope (vendor account, project, parent, and native identity)
- `Act` is the one vocabulary of plan, print, and journal: `Read`, `Create`, `Update`, `Gate`, `Cutover`, `Copy`, `Verify`, `Fence`, `Delete`, `Import`, `Forget`
- `Cause` holds one variant per relation: `Absent`, `Changed { paths }`, `Immutable { paths }`, `Drifted { paths }`, `Moved { from }`, `Unwanted`, `Pending`, `InputReplaced`, `InputUnknown`, `Expired`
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
- Each address stores a minimal record: physical identities, ownership claim, the last applied managed values in canonical form with each secret value sealed into the unit's credentials, its dependencies, and creation-only outputs sealed the same way
- Diff is three-way, over wanted, observed, and last applied values field by field, so a field a person changed by hand reads as `Drifted { paths }` beside a `Changed { paths }`, and a copied label proves no configuration equal (DESIGN 3435-3442)

Stages:
- `plan` resolves the document into the resolved backend: forms, defaults, placement, processes, and the order edges a kind needs (a volume before its container, a server's gate before its pooler, DESIGN 07.4), taking the host OS, earlier placements, and machine capacities as values
- Each system crate renders its own objects from the resolved backend and reads its endpoint into observed records, judging what it read where the read enters (Docker's error text, `launchctl` output)
- Kubernetes observation reads the live object, and a server-side apply dry-run under Zirbana's field manager renders the wanted object as the server would store it, so the diff compares like with like and stays pure
- Diff is one pure function per kind, `(wanted, observed, last applied) -> Option<(Change, Cause)>`, each change expanding into its ordered operations of the table above and an unchanged resource into none
- Deletion order comes from the dependencies recorded at the last apply joined with the wanted graph, so a removed resource still deletes after its dependents (OpenTofu `transform_destroy_edge.go:225-272`)
- Standalone `plan` mutates nothing, and an endpoint that exists only after an earlier operation (a machine not yet created) is a deferred observation, never an absence or a read failure

Plan basis and apply:
- Basis holds the document digest, the engine and description versions, each artifact digest, each read unit's `(lineage, serial)`, and each planned address's digest over the fields its diff read, never a whole endpoint
- Apply takes its locks, then checks the basis, then checks each native precondition (ETag, `resourceVersion`, UID, `If-Match`) immediately before the mutation it guards
- Operations whose inputs held `Unknown` render again from committed outcomes before their call; the new render fills values or drops work, and a render that adds a resource, a replacement, a destructive act, or a new order fails that operation as inconsistent and asks for a new plan (OpenTofu `node_resource_apply_instance.go:339-350,482-527`)

Walk:
- Graph is `petgraph::graphmap::DiGraphMap<OperationId, ()>`, its cycle check and topological order from `petgraph`, its ready set from in-degree
- Concurrency is a `tokio::sync::Semaphore` per endpoint: the processor count for a Docker endpoint (DESIGN 17.9), one guest operation at a time
- Vendor rates are a `governor` keyed rate limiter per quota scope the vendor states (account, token, endpoint) at its stated rate, each call taking every scope it falls under, a fact apart from concurrency (Cloudflare limits per account, token, and endpoint)
- Failed operations block their dependents, and independent branches finish and report every failure together
- Removed containers free their name before a create takes it (DESIGN 17.9)

Journal per unit, in the state bucket or file:
- `manifest` is one versioned object holding lineage, serial, holder claims, the accepted chain of entries, and checkpoint, written under `If-Match` of its last version
- Entries are immutable objects `journal/<serial>/<id>`, each id drawn once, written under `If-None-Match` and accepted when a manifest write appends that id to the chain; an entry outside the chain (a run stopped between both writes) is read past and removed at the next checkpoint
- `Request { operation, idempotency key, request fingerprint, valid until }` is accepted before its mutation starts, carrying the key the vendor takes (Cloud Control `ClientToken` valid 36 hours, Stripe `Idempotency-Key`), so every call a vendor saw has an accepted `Request`
- `Receipt { operation, receipt }` records an asynchronous operation's handle (Cloud Control `RequestToken`, ARM `Azure-AsyncOperation`, a DigitalOcean action) before polling
- `Outcome { operation, Applied { physical id, record } | Failed { error } | Unresolved }` closes each operation, and a timeout or lost answer is `Unresolved`, never `Failed`
- Checkpoint writes the snapshot, then a manifest raising the serial and carrying every `Request` with no `Applied` or `Failed` outcome into the new chain; entries below that serial are pruned after, and recovery reads the chain of the manifest's serial alone
- Recovery covers every `Request` with no `Applied` or `Failed` outcome, a recorded `Unresolved` among them: it plans a `Read` with cause `Pending`, then recovers by replay inside the key's validity, by polling its receipt, by the ownership mark, or by import of a recorded native identity; with no evidence left the operation stays `Unresolved`, the run stops naming it, and no operation over its mutation scope starts
- Replacement of an object whose creation-only output was lost happens only through a plan a person approves, never as automatic recovery

Locks and ownership:
- Locks are holder claims with a lease in each unit's manifest: an exclusive claim per mutated unit, and a shared claim per unit a plan only reads, held through the apply, so an environment apply waits on the app applies reading it, app applies over one environment run beside each other, and the `account` unit locks only when it changes
- Units a plan only reads are also pinned by `(lineage, serial)` in its basis, so a change between plan and apply fails the basis check
- Holders start no operation once their lease cannot be renewed, and a new holder waits a full lease past the last renewal, then recovers each outstanding `Request` before any operation over its mutation scope, since neither a state write nor an expired lease fences a vendor call
- Logical ownership (the unit owning an address) is apart from physical mutation scope (vendor account, project, parent, native identity)
- Ownership marks go wherever the vendor holds tags, labels, a description, or a record comment (Alchemy's `alchemy:` tag, Docker labels); a plan meeting another backend's mark refuses the object by name, and `adopt` is the command planning an `Import` of it
- Shared native documents (a tailnet policy file, a zone's settings) hold one owned fragment per backend, written through the vendor's conditional write (ETag), which keeps every other fragment (DESIGN 2769-2789)
- Untaggable objects need a durable ownership claim, an import of their native identity, or vendor-enforced uniqueness, read at `plan`; `check` reads one definition offline and judges no second backend

Placement:
- One requirements model: machines' allocatable memory, CPUs, GPUs, and disk; things' requests; place rows; previous placement records
- Capacity of a vendor machine comes from generated size tables of every compute vendor, which `vendors`' `bump` binary writes over each generated client when `cargo xtask bump` runs it, so `xtask` names no client; an owned machine's comes from a `Read` its first apply runs before placing anything on it
- Machine placement filters feasible machines, then ranks by DESIGN 14.4's order (stay, fewest of that process, fewest things, first by name), Nomad's feasibility then ranking
- Each placement is recorded at the apply that makes it and read back, so a later machine or release moves nothing running
- Under `'cluster'` the requirements become pod requests, spread constraints, and node selectors, the engine records the node Kubernetes chose, and a stateful instance keeps its volume's node binding

Vendor resources in the same graph:
- Vendor kinds are `ResourceKind` variants served by `vendors`, endpoint `Vendor { account, region }`, lifecycle of section 02
- Machines a vendor rents (a Droplet) and the containers placed on them form one graph: the machine's address is an input of its baseline operations, which are inputs of its containers, so one plan shows the chain

### [01.3]-[CODE]

| [INDEX] | [CODE]                                                                                                                                                      | [FATE]                                                                                                                                                                      |
| :-----: | :---------------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `planner/src/{plan,share,machine,proxy,variables,error}.rs`, `docker.rs` `planned`, `parts`                                                                 | Rewrite as each system's render and diff                                                                                                                                    |
|  [02]   | `planner/src/docker/{registry,deadline,probe}.rs`, `session.rs`, `tend.rs`, `supervisor.rs:390-398`, `supervisor/{launchd,systemd}.rs`, `docker.rs:654-680` | Keep, moved into their system crates                                                                                                                                        |
|  [03]   | `executor/src/lib.rs`                                                                                                                                       | Delete; the walk joins `deployment`, stage order becomes edges                                                                                                              |
|  [04]   | `store/src/bucket.rs`                                                                                                                                       | Rewrite: manifest, journal entries, checkpoints over `aws-sdk-s3`                                                                                                           |
|  [05]   | `store/src/file.rs`                                                                                                                                         | Keep as the file form of the same manifest                                                                                                                                  |
|  [06]   | `store/src/exchange.rs`, `record.rs` port draws                                                                                                             | Delete; calls use `reqwest` at their owner, port draws join `docker`                                                                                                        |
|  [07]   | `resolver/src/{placement,processes}.rs`, `lib.rs` two paths                                                                                                 | Rewrite as one path in `plan`, `local` an environment of one machine, the refusals of a cluster, of several machines with no `place`, and of replicas replaced by placement |
|  [08]   | `resolver/src/instances.rs` form order, `keep.rs`                                                                                                           | Keep, moved into `plan`                                                                                                                                                     |
|  [09]   | `drivers/src/docker.rs` `changed`                                                                                                                           | Rewrite: recreate order leaves for the operation graph                                                                                                                      |
|  [10]   | `cli/src/commands/plan.rs:119-120` state check writing the bucket                                                                                           | Rewrite: the capability check moves to bootstrap in `deployment`                                                                                                            |

### [01.4]-[RISKS]

| [INDEX] | [RISK]                                                            | [TRIAL]                                                                                                                                 |
| :-----: | :---------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | One graph bends for a kind (a share's steps, a guest's lifecycle) | Port `local`'s whole plan (guest, engine copy, timer, containers, daemons, shares) and print it                                         |
|  [02]   | Re-render at apply widens the approved work                       | Machine unknown at plan, a container naming it: the container renders again, a new replacement fails it                                 |
|  [03]   | Recovery misreads an interrupted create                           | Kill a run between an entry's write and its acceptance, and between a create and its `Outcome`, rerun: one object, found by key or mark |
|  [04]   | Manifest and entries race under one unit                          | Two runs on one unit: the second refused at the holder claim, every entry accepted through the manifest                                 |
|  [05]   | Lock takeover while the old holder still mutates                  | Stop a holder's renewals mid-apply: it starts nothing more, and the taker waits a full lease                                            |
|  [06]   | Placement moves a stateful part                                   | Add a machine to an environment holding PostgreSQL: nothing moves, a new replica lands by DESIGN 14.4                                   |
|  [07]   | Fresh machine planned before it exists                            | Plan, apply, plan again on a new machine: the first plan defers its reads, the second holds no operation                                |

## [02]-[VENDOR_LAYER]

### [02.1]-[DECISION]

Zirbana integrates each vendor's API itself in Rust: its client from the vendor's official Rust SDK, else a private client package generated from the vendor's pinned spec by openapi-generator over a Redocly-filtered document, else a typed decode at the boundary; each resource kind's lifecycle is decoded from the vendor's own metadata where it publishes some and written as typed Rust where only behavior states it, scoped by a capability matrix of the ten companies.

### [02.2]-[FORM]

Clients by source:

| [INDEX] | [SOURCE]                 | [VENDORS]                                                                                        | [CLIENT]                                                                                   |
| :-----: | :----------------------- | :----------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------- |
|  [01]   | Smithy                   | AWS                                                                                              | Official `aws-sdk-*`: `aws-sdk-cloudcontrol` where handlers serve, a service SDK otherwise |
|  [02]   | S3 API                   | State bucket, R2, B2, SeaweedFS, RustFS                                                          | `aws-sdk-s3` with each endpoint, `aws-sdk-iam` for SeaweedFS's IAM                         |
|  [03]   | Protobuf                 | Google Cloud                                                                                     | Official `google-cloud-*`, their pagination, operations, and retries                       |
|  [04]   | Discovery                | Compute Engine                                                                                   | Official `google-cloud-compute-v1`, lifecycle in Rust                                      |
|  [05]   | Kubernetes OpenAPI       | K3s, any cluster                                                                                 | `kube` over `k8s-openapi`                                                                  |
|  [06]   | Official Rust SDK        | Resend                                                                                           | `resend-rs` (`resend/resend-rust`), `rustls-tls`, defaults off                             |
|  [07]   | Swagger 2.0, ARM         | Azure                                                                                            | Generated client over the bundled spec, `azure_identity` for tokens                        |
|  [08]   | OpenAPI 3.x              | DigitalOcean, Cloudflare, Hetzner, Tailscale, Neon, Vercel, Fly.io, GitHub, Incus, Stripe, Aiven | Generated client package per vendor                                                        |
|  [09]   | Per-page OpenAPI         | Doppler, Backblaze B2 native API                                                                 | Generated over the document assembled from the vendor's pages                              |
|  [10]   | No published description | Any vendor so found                                                                              | Typed decode of each answer at the boundary                                                |

Generation pipeline, run by `cargo xtask write` and repeated by `cargo xtask check`, which fails a generated file that differs, as tried in `vendor-generation-trial.md`:
1. Pins: each vendor's spec source (repository commit, or URL with the SHA-256 of the bytes read), as `google-cloud-rust`'s `librarian.yaml` pins googleapis; Stripe pins `openapi.spec3.json`, since Redocly cannot bundle `openapi.spec3.sdk.json`, whose `$ref`s inside `x-stripeProperty` and `x-stripeParam` exhaust it, and the plain file holds every path the SDK file holds
2. Corrections: RFC 6902 patch files beside the pin, applied by `json-patch`, each opening with `test` operations so a moved spec fails the patch by name: DigitalOcean's integer ids take `format: int64`, which the generator otherwise writes as `i32`, and Cloudflare's `enum: [null]` leaves each selected schema, which the generator writes as an empty enum
3. Selection: Redocly CLI `bundle` with the `filter-in` decorator over the matrix's operation IDs and `--remove-unused-components`, one `apis` entry per vendor in one `redocly.yaml`, which also inlines ARM's cross-file `$ref`s into one reference-closed document; the generator's `FILTER` selects nothing, since the `rust` target writes every operation it marks `x-internal`
4. Generation: one `openapi-generator batch` over every vendor in one JVM, `rust` target, `library=reqwest`, `supportMultipleResponses=true`, `useChrono=false` (its `chrono` row fails the bans), under Zirbana's template directory, with an `.openapi-generator-ignore` `xtask` writes dropping `README.md`, `git_push.sh`, `.travis.yml`, and `.gitignore`
5. Templates: `api.mustache` keeps the status and headers in `ResponseContent` and decodes the success and error body by `status.as_u16()`, since the stock template drops the status, fails Azure's bodiless 202 create as a decode error, and its `#[serde(untagged)]` enum picks a variant by shape; its form branch encodes each property by the request body's `encoding` (`deepObject`, `explode`) through a form encoder, since Stripe reads `enabled_events[]` where `to_string()` writes `a,b`, and it prefixes `models::` only where a parameter is no form parameter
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
- Rows are resource kinds, derived by walking BRIEF [04]'s ten companies through BRIEF [07]'s categories and DESIGN 06.1's members and forms (`digitalocean.server` needs a Droplet, an SSH key, a firewall, a volume, a reserved IP; `aiven.cache()` an Aiven service)
- Each row states: kind, vendor, requests and companies reaching it, operation IDs, lifecycle source, identity, ownership mark, idempotency scope and retention, recoverable identifiers, secret-return rule, recovery after an ambiguous create, and its case under the `account` profile
- `xtask` decodes it with `serde` into typed rows for selection; `vendors` decodes the same file into rows keyed by `plan::ResourceKind`, refusing a row naming no vendor kind and a vendor kind with no row, and no Docker, supervisor, share, or cluster kind takes a row
- Kinds count as built when their case passes under the `account` profile, and an enum variant proves no coverage
- Vendor-wide ratings form no row
- Matrix's first draft is a deliverable of this foundation, written before any vendor module

Lifecycle decoded from vendor metadata in `xtask`, written as typed tables `vendors` reads:

| [INDEX] | [VENDOR]     | [METADATA]                                                                                                                                                | [READ_BY]                                         |
| :-----: | :----------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------ |
|  [01]   | AWS          | Registry schema: `primaryIdentifier`, `createOnlyProperties`, `readOnlyProperties`, `writeOnlyProperties`, conditional create-only, `handlers`, `tagging` | `serde` decode of the meta-schema form            |
|  [02]   | Google Cloud | `google.api.field_behavior`, `google.api.resource`, `google.longrunning.operation_info` on AIP services                                                   | Official `protoc` descriptor set, `prost-reflect` |
|  [03]   | Azure        | `x-ms-mutability`, `readOnly`, `x-ms-secret`, `x-ms-long-running-operation` of the bundled spec                                                           | `serde` decode of the bundled document            |

Kubernetes lifecycle is `kubernetes`'s own, never a generated table: field managers, dry-run, `resourceVersion` and UID preconditions, and no forced ownership unless a plan states it.

Lifecycle written as typed Rust per kind, where no metadata states it: OpenAPI vendors (whose specs hold no replacement rules), Compute Engine and other Discovery APIs, polling DigitalOcean actions, convergence lag (a read lagging a finished change), action chains (IPv6 enabled as an action, disabled as a replacement), delete-before-create orders, retries honoring `Retry-After`, and readiness. No cross-vendor lifecycle language and no Terraform-generation extension enters.

Boundaries, one client per vendor serving all three:

| [INDEX] | [BOUNDARY]       | [HOLDS]                                                                                        | [RUNS_IN]                          |
| :-----: | :--------------- | :--------------------------------------------------------------------------------------------- | :--------------------------------- |
|  [01]   | Provisioned      | Machines, DNS records, buckets, tunnels, tailnet keys, secret projects, branches, mail domains | Operation graph, journaled, locked |
|  [02]   | Engine bootstrap | State bucket before any state, account and token check, secret store read before a plan        | `deployment`, outside every unit   |
|  [03]   | Runtime delivery | Mail and push sent, vendor events verified, deduplicated, and replayed, webhooks delivered     | Relay (section [08])               |

Bootstrap holds no exemption: account and credential prerequisites are stated, the state bucket's creation takes a stable identity recovered by the vendor's documented operation, and its record enters state once state exists.

Bootstrap reads in one acyclic order:
1. Inputs: the state store's credential and the operator's or CI's age identity, read from the run's environment (CI's repository secrets, the operator's keychain), never from a record inside the store
2. Bucket: the state bucket sits at the hosted object storage form the backend's `forms` names, which check requires of a backend with machines, so state never sits on a store its own graph creates
3. Secrets: the self-hosted secret store's records open by that identity, the root key among them
4. State: sealed objects open by the root key, and planning starts

Ledger rows the vendors' own sources need, each a `deny.toml` row with its reason, listed from the resolved feature and target graphs of the musl trial:
- `time` enters through the five direct dependents the trial's graph shows (`aws-config`, `aws-sigv4`, `aws-smithy-types`, `google-cloud-auth`, `google-cloud-wkt`), each later one (`plist`, `azure_identity`) taking its wrapper row in the change whose graph adds it, and `jiff` stays the one time type of Zirbana's own code
- `reqwest` becomes the one HTTP client of Zirbana's own calls, since Google's, Resend's, and the generated clients use it, and `deny.toml` drops its ban; `hyper` stays beneath `bollard`'s Docker transport, `aws-smithy-http-client`, and `tonic`, and its `client::conn::http1` serves HTTP over a stream the engine opened (an SSH channel to a machine's probe or registry), which `reqwest` cannot take
- Duplicate versions take `skip` rows naming their source: `syn@2`, `base64@0.22` (in place of today's `base64@0.23` row, since the SDKs and `reqwest` hold 0.23 and `tonic` and `bollard` 0.22), `rand@0.9`, `rand_core@0.9`, and `getrandom@0.3`, and `tower-http` 0.7 under `kube-client` once a graph holds it
- `miette` stays banned: `protoc` replaces `protox`, and `prost-reflect` runs with default features off

### [02.3]-[CODE]

| [INDEX] | [CODE]                                                                                    | [FATE]                                                                             |
| :-----: | :---------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------- |
|  [01]   | `providers/src/digitalocean.rs` sizes and regions by hand                                 | Rewrite: known names read through the generated client by `bump`                   |
|  [02]   | `providers/src/lib.rs` central matches, Terraform credential names                        | Rewrite: vendor options in `document`, lifecycle in `vendors`                      |
|  [03]   | `types/src/secret.rs` `Credential` as nested text arrays                                  | Rewrite: one typed variable name per credential, the one its vendor's client reads |
|  [04]   | `drivers/src/secrets.rs` Doppler by hand                                                  | Rewrite over the generated Doppler client                                          |
|  [05]   | `store/src/bucket.rs:112-160` Cloudflare calls, `error.rs:43-52`                          | Move into bootstrap of `deployment` over the Cloudflare client                     |
|  [06]   | `store/src/bucket.rs:162-219`, `drivers/src/share/seaweedfs.rs:154-209` hand S3 transport | Rewrite over `aws-sdk-s3` and `aws-sdk-iam`                                        |
|  [07]   | `cloudflare.rs` `API`, `REGION`, `endpoint`                                               | Keep in `vendors`' Cloudflare module                                               |
|  [08]   | ARCHITECTURE 02.4, 03 row [01], PLAN 02.11 trials [01] to [03]                            | Delete every mention of `tofu`                                                     |

### [02.4]-[COSTS]

| [INDEX] | [COST]                                                                                                                 | [EVIDENCE]                                |
| :-----: | :--------------------------------------------------------------------------------------------------------------------- | :---------------------------------------- |
|  [01]   | Every lifecycle rule a provider encodes is Zirbana's per kind: ignored fields, set correlation, write-only values      | `objchange.go`, `vendors-clients.md` 07.5 |
|  [02]   | Hand lifecycle is large where vendors state none: Alchemy holds 774 lines for Droplet                                  | `vendors-clients.md` 01.3                 |
|  [03]   | Spec quality sets client quality: Cloudflare needed 2,902 patch files in distilled                                     | `vendors-clients.md` 01.1, 07.5           |
|  [04]   | Google holds no uniform resource API, and Compute Engine's protos carry no field behavior                              | `vendors-clients.md` 02, `compute.proto`  |
|  [05]   | Cloud Control leaves write-only properties invisible to drift and patches nested fields coarsely                       | `vendors-clients.md` 02                   |
|  [06]   | Azure holds no generated Rust management crates beyond Key Vault                                                       | `vendors-clients.md` 04.1                 |
|  [07]   | Generated clients hold no retries, pagination, or waits, which each kind's lifecycle supplies                          | `vendors-clients.md` 04.2                 |
|  [08]   | Creation-only secrets with no import (Stripe signing secret, Tailscale auth keys) recover only by approved replacement | Stripe event destination API              |
|  [09]   | Generated clients follow their spec's breaking changes, found at regeneration                                          | `vendors-clients.md` 06                   |

### [02.5]-[RISKS]

Trial of 2026-11-29 passed DigitalOcean, Cloudflare after its patch, Azure ARM, `aws-sdk-cloudcontrol`, `google-cloud-storage`, and `protoc` with `prost-reflect` through `cargo deny` and both musl links, and regenerated byte-identical trees on a Mac and on Linux arm64. Risks still open:

| [INDEX] | [RISK]                                             | [TRIAL]                                                                                                                                       |
| :-----: | :------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Lifecycle source fails end to end                  | Droplet, R2 bucket with CORS and lock, Cloud Control `AWS::S3::Bucket`, GCS bucket: create, no change, drift, replace, import, delete, resume |
|  [02]   | Stripe's client fails under the rebuilt templates  | Stripe from `openapi.spec3.json` compiles, and a webhook endpoint's `enabled_events` leaves as `enabled_events[]`                             |
|  [03]   | Status decode misreads an answer                   | Azure's bodiless 202 create returns its status and `Azure-AsyncOperation`, and an error body decodes by its status alone                      |
|  [04]   | Untried SDKs break the ledger or the musl targets  | `cargo deny check` and both musl links over `kube`, `resend-rs`, `aws-sdk-s3`, and `azure_identity`                                           |
|  [05]   | `aws-sdk-s3` defaults break an S3-compatible store | State manifest, R2, SeaweedFS, and RustFS calls with `request_checksum_calculation` at `when_required`                                        |

## [03]-[INTERFACE_DESCRIPTION]

### [03.1]-[DECISION]

Every shape Zirbana owns keeps `serde` as its one codec and `schemars` as its one description derive, and `codegen` decodes the `Schema` that `schemars` builds in process into one description by a typed decode of the wire grammar, with roles as typed values at their declaring fields and variants.

### [03.2]-[FORM]

- `schemars_derive` reads serde's own attributes through `serde_derive_internals` (`schemars_derive-1.2.3/src/ast/from_serde.rs`), so renames, tags, `deny_unknown_fields`, and defaults reach the schema as serde reads them, and no second derive parses them
- `xtask` builds `SchemaGenerator::default().root_schema_for::<Document>()` in process, and `codegen` decodes that `Schema` with `serde` into the description
- Decoding reads the wire grammar alone: references, required fields, nullability, scalars, records with `additionalProperties: false`, maps, lists with `minItems`, word sets, tagged unions, `default`, and roles; a keyword outside that grammar fails the decode by name, and no Rust representation is inferred
- Defaults reach builders as the values `schemars` writes from `#[serde(default)]` and container defaults (probe: `"default": 7`, `"default": 0`, `"default": null`), which `schema.rs:203` drops today
- `schemars` writes a field's `default` only when the field's type implements `Serialize` and no `skip_serializing_if` meets the default (`schema_exprs.rs:714`, `_private/mod.rs:183-197`), so every defaulted shape of `document` derives `Serialize` and no defaulted field skips its own default
- `Role` is one typed enum in `document`, attached by `#[schemars(transform = ...)]` at its declaring field or variant and written as `x-zirbana`: `Builder` on a variant, `Positional(n)` on each positional field, `Identity`, `Kind`, `Keys`, `Key`, `Attach`, `Reference`, `EngineVersion`, `Forms`
- Tagged variants carry their `Builder` role, so the decode never reads a variant from a one-key object or a `const`
- Links name their target type by `JsonSchema::schema_name()`, so no role holds a type name as text
- Key links name the keyed map they draw from by a variant of one enum in `document` (`KeySet::Needs`, `KeySet::Settings`): the map field carries `Keys(KeySet::Needs)`, each field drawing a key from it carries `Key(KeySet::Needs)`, and the decode pairs both ends by value, so no role holds a field name as text
- Builder modules are a typed value of the `Builder` role, `Module::Root` or `Module::Vendor(Vendor)` over the `Vendor` enum of `document`, since `module_path!()` in a variant's attribute names its enum's module (`slots`), never the vendor's, and a serde tag is text
- Validation checks the cross-shape rules alone: duplicate positions, a link with no target, a key set with no map, and spellings two languages collide on
- One decode yields every language's spelling as overlay data (Pulumi's `language` overlays), and each writer reads that one description (Aspire's `AtsContext`); the decoded description is an `insta` snapshot
- `zirbana.schema.json` at the root is that same `Schema` written for editors and review, read by no generator
- Decoding stays strict over `serde`: `tagged.rs`'s `Strict` and `Tagged`, `serde_with`'s `MapPreventDuplicates`, `nutype` checked values, and `serde_path_to_error` paths
- Decode reports the malformed value with its path and stops, and a decoded document then runs its independent checks, every refusal reported together through `validated` and `nonempty-collections` (DESIGN 02.4)
- Writers stay Zirbana's over `genco`, since no generator emits the builder form (positional, options, attach, keyed values)
- Canonical RFC 8785 bytes of requests and records come from `serde_jcs` over the same `serde` types

### [03.3]-[CODE]

| [INDEX] | [CODE]                                                         | [FATE]                                                                                       |
| :-----: | :------------------------------------------------------------- | :------------------------------------------------------------------------------------------- |
|  [01]   | `codegen/src/schema.rs`                                        | Rewrite as the typed decode of the wire grammar, reading `default`                           |
|  [02]   | `codegen/src/description/read.rs`, `description.rs`            | Rewrite: one decode over explicit roles, no inference from schema shapes                     |
|  [03]   | `types/src/role.rs`                                            | Rewrite in `document`: positions as ordinals on fields, modules and key sets as typed values |
|  [04]   | `types/src/tagged.rs`                                          | Keep, moved into `document`                                                                  |
|  [05]   | `nutype` text types (`Name`, `Domain`, `Key`, `Folder`)        | Keep                                                                                         |
|  [06]   | `codegen/src/{typescript,python}/builders.rs`                  | Rebuild: one language-neutral accept list, no exponential overloads                          |
|  [07]   | `typescript/src/test.ts` hand wire types, worker `messages.rs` | Generated from their `JsonSchema` shapes, the session's wire types held in `document`        |
|  [08]   | `zirbana.schema.json`                                          | Keep as the editors' file                                                                    |

### [03.4]-[RISKS]

| [INDEX] | [RISK]                                                     | [TRIAL]                                                                                                              |
| :-----: | :--------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Wire form of a shape lies outside the decoded grammar      | Decoding `Document` whole: each refusal names a keyword, each builder equals today's but for intended fixes          |
|  [02]   | `default_field_values` defaults miss the schema            | Every defaulted field of `Document` carries its `default`, its type `Serialize`, checked in the description snapshot |
|  [03]   | Field-level roles land beside a `$ref` the decode misreads | Positional field typed by a `$defs` entry decodes its role and its target together                                   |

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

| [INDEX] | [NAME]                                  | [SOURCE]                                                                                                                                      |
| :-----: | :-------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `interface`                             | SHAPE 01: the planes consumers meet, Declare (`document`, `codegen`), Act (`cli`), Test (`session`)                                           |
|  [02]   | `document`                              | DESIGN 02 `[DOCUMENT]`; absorbs `types`, `catalog`, and vendor options, as every consumer takes all four                                      |
|  [03]   | `codegen`                               | Pulumi `pkg/codegen`, Dagger `cmd/codegen`; `generation` names a state generation in `plan` and NixOS                                         |
|  [04]   | `session`                               | DESIGN's fixture session                                                                                                                      |
|  [05]   | `cli`                                   | Typst, wasmtime, sqlx name the engine's package `-cli`; binary `zirbana`                                                                      |
|  [06]   | `reconciliation`                        | Desired state reconciled against observed (Compose `reconcile.go`, Kubernetes)                                                                |
|  [07]   | `plan`                                  | Terraform's and OpenTofu's word, whose plan phase evaluates configuration too                                                                 |
|  [08]   | `state`                                 | OpenTofu `internal/states`, Pulumi state; replaces `store`, which collides with the Stores area                                               |
|  [09]   | `shares`                                | DESIGN's share procedure; `parts` names a broad word over one kind                                                                            |
|  [10]   | `deployment`                            | Pulumi `pkg/resource/deploy`, whose `Deployment` runs steps over a journaled snapshot                                                         |
|  [11]   | `containers`                            | OCI's word for what `docker`, `image`, and `kubernetes` build and run; BRIEF's Compute spans `hosts` too                                      |
|  [12]   | `docker`, `image`, `kubernetes`         | Each system's name; `image` is the OCI image specification's word                                                                             |
|  [13]   | `hosts`, `ssh`, `machine`, `supervisor` | Computers the engine reaches; the protocol's name; SHAPE's kind; launchd's and systemd's word                                                 |
|  [14]   | `integrations`, `vendors`, `relay`      | BRIEF [07] area [10]; SHAPE's vendor modules; the field's word for a program receiving and forwarding messages, as SMTP and webhook relays do |
|  [15]   | `clients`, `<vendor>`                   | openapi-generator's output, an API client per vendor; a child omits its parent's word                                                         |
|  [16]   | `background-work`, `worker`             | BRIEF [07] area [07]; Temporal's and apalis's `worker`                                                                                        |
|  [17]   | `ResourceKind`, `StateUnit`             | `Kind` names the declaration identity kinds of `document`, and `Unit` a systemd unit and a container's command                                |

Binary name: private package `zirbana-cli` with `[[bin]] name = "zirbana"`, since the published Rust declaring package owns `zirbana` on crates.io and Cargo refuses two members of one name; the installed program has one name.

### [04.4]-[DIRECTIONS]

- `document` names no member; `codegen` and `plan` read `document` alone
- `state` reads `plan` and `document`, and `ssh` reads `document`
- System crates (`docker`, `image`, `kubernetes`, `machine`, `supervisor`, `shares`, `vendors`) read `plan` and `document`
- `docker`, `image`, `kubernetes`, `machine`, and `supervisor` read `ssh`; `image` and `machine` read `docker`; `shares` reads `worker` for the work schema's installer; `vendors` reads the `clients` packages
- `relay` and `gateway` read `document`, `worker`, and the `clients` packages and official SDKs they call, and `cli` alone reads them
- `deployment` reads `plan`, `state`, `codegen`, `ssh`, and every system crate
- `session` reads `deployment` and `document`; `cli` reads `session`, `deployment`, `codegen`, `relay`, and `gateway`, and stays a thin entry
- `worker` reads no engine crate, and `worker-c` and the binding crates read `worker`
- `xtask` reads `document`, `codegen`, and `worker` with its `schemars` feature, and `bump` runs `vendors`' `bump` binary in place of naming a client
- `zirbana-testing` reads no engine crate, and `zirbana-testing-engine` reads `zirbana-testing` and the engine binary through Cargo's artifact edge
- `cargo xtask check` fails when the resolved closure of `document`, `codegen`, or `plan` reaches `tokio`, `hyper`, `reqwest`, `bollard`, `russh`, `kube`, `sqlx`, `redis`, `fs-err`, `tempfile`, `ignore`, `gix`, `sysinfo`, `rustix`, `cargo_metadata`, an `aws-*`, `azure_*`, or `google-cloud-*` crate, or a `clients` package, since `deny.toml` wrappers check direct edges alone (`deny.toml:17-20`, `bans.rs:570-575`)
- Manifests group rows by responsibility with dividers (`[PACKAGE]`, `[TARGETS]`, `[DEPENDENCIES]`, `[LINTS]`), and the root catalog by responsibility, never by vendor

Cycles and leaks of the proposal and its first moves, and where each breaks:

| [INDEX] | [CYCLE]                                                                                   | [BREAK]                                                                                                                     |
| :-----: | :---------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `plan`'s closed `ResourceKind` held system bodies; systems read `plan`                    | `ResourceKind` is a unit enum; bodies stay in each system, and `deployment` holds the closed `Resource` enum over them      |
|  [02]   | Walk in `plan` wrote `state`; `state` read `plan`                                         | Walk and journal writes sit in `deployment`, above both                                                                     |
|  [03]   | `state`'s bucket bootstrap called `vendors`; `vendors` read `plan`                        | Bootstrap sits in `deployment`, and `state` opens a bucket it is handed                                                     |
|  [04]   | `xtask` derived selection from `vendors`, which needs generated clients                   | Selection reads `matrix.toml` and pins alone                                                                                |
|  [05]   | `xtask bump` wrote size tables through generated clients                                  | `vendors`' `bump` binary writes them, and `cargo xtask bump` runs it                                                        |
|  [06]   | `refusal.rs` into `document` named `registry.rs`'s `Registry`, moved into `image`         | Registry hosts and `HUB_KEY` in `document`; `DOCKER_AUTH_CONFIG`, credentials, reads, and pushes in `image`                 |
|  [07]   | `host.rs` into `supervisor`, named by `document`, `plan`, `ssh`, and `docker`             | `Os`, `Scope`, and `Supervisor` in `document`                                                                               |
|  [08]   | `folder.rs` into `docker`, read by `supervisor`, `image`, `session`, and `state`          | The engine folder's layout, pure, in `plan`                                                                                 |
|  [09]   | `tend.rs` into `supervisor` read Docker objects and snapshots                             | Each system's expiry and trims in its crate, the sweep composed in `deployment`                                             |
|  [10]   | `variables.rs` into `session`, read by `exec` in `deployment` below it                    | Connection values in `plan`, the fixture protocol alone in `session`                                                        |
|  [11]   | `cli/src/resources` into `codegen` wrote files and ran `cargo metadata`                   | Writers in `codegen` over values, file reads, Cargo calls, and writes in `deployment`                                       |
|  [12]   | `fetch.rs` into `machine`, called by `docker` for `limactl` and Docker's install script   | Each owner fetches its pins over `reqwest`; `docker` owns Docker's install, which `machine` calls for a baseline            |
|  [13]   | `docker` ran the builds and pushes `image` holds, and `image` reads `docker`              | `image` builds and pushes, and `deployment` orders it before the container and hands `docker` the image's digest            |
|  [14]   | Session wire types in `session`, above `deployment`, generated by `xtask`                 | Wire types in `document`                                                                                                    |
|  [15]   | `shares` read Docker's archive, signalled a pooler, and reached ports on this computer    | Files in containers are `docker` kinds whose bytes `shares` renders, and `shares` connects at an address `deployment` opens |
|  [16]   | `planner/src/docker/registry.rs` into `docker` and `drivers/src/registry.rs` into `image` | Registry credentials and calls whole in `image`                                                                             |

Leak of the proposal: `document` read `catalog` (`sqlx`, `redis` procedures) and `vendors` (SDK clients), and `codegen` and `xtask` read `document`, so every client linked into generation. Procedures moved to `shares`, clients to `clients` and `vendors`, and resolution into `plan`, which names no system.

### [04.5]-[MOVES]

| [INDEX] | [FROM]                                                                                                                                                             | [TO]                                                                                                                              |
| :-----: | :----------------------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `types/src/{identity,keep,measure,refusal,secret,category,role,tagged,host}.rs`                                                                                    | `document`, `identity.rs` split by concept                                                                                        |
|  [02]   | `types/src/registry.rs`                                                                                                                                            | Registry hosts and `HUB_KEY` to `document`; `DOCKER_AUTH_CONFIG` decode and credentials to `image`                                |
|  [03]   | `document/src/*`, `catalog/src/*` options, pins, images, share plans, `catalog/src/bases.rs` option types, `providers/src/*` options                               | `document`                                                                                                                        |
|  [04]   | `drivers/src/share/{postgres,valkey,seaweedfs,traefik}.rs`, `planner/src/share.rs`, `proxy.rs`                                                                     | `shares`                                                                                                                          |
|  [05]   | `drivers/src/secrets.rs`, `providers/src/*` calls                                                                                                                  | `vendors`                                                                                                                         |
|  [06]   | `resolver/src/*`, `planner/src/{plan,variables,folder}.rs`                                                                                                         | `plan`, rewritten                                                                                                                 |
|  [07]   | `executor/src/lib.rs`                                                                                                                                              | `deployment`, rewritten                                                                                                           |
|  [08]   | `store/src/{bucket,error}.rs`, `record.rs` records and secret draws, `file.rs` `files` and `updated`                                                               | `state`                                                                                                                           |
|  [09]   | `store/src/record.rs` `ported`                                                                                                                                     | `docker`                                                                                                                          |
|  [10]   | `planner/src/docker{.rs,/access,deadline,guest,probe}`, `drivers/src/docker{.rs,/access,context,guest,probe,sweep}.rs`                                             | `docker`                                                                                                                          |
|  [11]   | `drivers/src/{git,registry}.rs`, `drivers/src/docker/{solve,registry}.rs`, `planner/src/docker/registry.rs`, `catalog/src/bases.rs` recipes, `catalog/src/bases/*` | `image`                                                                                                                           |
|  [12]   | `drivers/src/ssh.rs`                                                                                                                                               | `ssh`                                                                                                                             |
|  [13]   | `drivers/src/fetch.rs`                                                                                                                                             | `fetched` and `installed` at each owner over `reqwest`; `exchanged` at `supervisor` and `image` over `hyper`                      |
|  [14]   | `planner/src/machine.rs`, `drivers/src/machine.rs`                                                                                                                 | `machine`                                                                                                                         |
|  [15]   | `planner/src/supervisor{.rs,/}`, `drivers/src/supervisor{.rs,/}`                                                                                                   | `supervisor`                                                                                                                      |
|  [16]   | `planner/src/tend.rs`                                                                                                                                              | Container expiry to `docker`, daemon and log trims to `supervisor`, snapshot and root trims to `image`, the sweep to `deployment` |
|  [17]   | `planner/src/session.rs`, `cli/src/commands/session{.rs,/}`                                                                                                        | `session`, its wire types to `document`                                                                                           |
|  [18]   | `cli/src/commands/{plan,apply,up,unlock,tend,probe,exec}.rs` logic, `local.rs`                                                                                     | `deployment`; `local.rs` dissolved                                                                                                |
|  [19]   | `cli/src/resources{.rs,/}`                                                                                                                                         | Writers to `codegen`; file reads, `cargo metadata`, and writes to `deployment`                                                    |
|  [20]   | `codegen/src/*`                                                                                                                                                    | `codegen`                                                                                                                         |
|  [21]   | `worker/*`                                                                                                                                                         | `background-work/worker`                                                                                                          |
|  [22]   | `drivers/src/lib.rs` `locked` and `tried`, `store/src/file.rs` `written`                                                                                           | Dissolved: each owner calls `fs-err`'s `File::lock` and `try_lock` and `tempfile`'s `NamedTempFile::persist`                      |
|  [23]   | `drivers/src/error.rs`, `planner/src/{lib,error}.rs`, `store/src/exchange.rs`, `types`, `catalog`, `providers`, `resolver`, `executor`                             | Deleted                                                                                                                           |

### [04.6]-[RISKS]

| [INDEX] | [RISK]                                                           | [TRIAL]                                                                                                 |
| :-----: | :--------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------ |
|  [01]   | Pure crate gains a client through a new edge                     | `cargo xtask check` over a branch adding `tokio` to `plan` fails by name                                |
|  [02]   | `document` grows past one concept's folder form                  | Concept folders under its root (`members/`, `vendors/`) with each module private                        |
|  [03]   | `deployment`'s closed `Resource` enum drifts from `ResourceKind` | Each system's object constructor sets its address from its own body, and a mismatch is unstatable       |
|  [04]   | Moves leave an edge [04.4] does not draw                         | `cargo deny check` over `deny.toml` rows written from the edges of [04.4] alone, each refusing the rest |

## [05]-[TESTS]

### [05.1]-[DECISION]

Suites sit under `tests/` mirroring `crates/`, one package per tested crate, and every case of a crate's subject sits in that crate's suite, whatever it needs. A case needing a system outside the process and the computer's own tools sits in a module named for that system, and nextest profiles select by those names: the default profile runs every case whose system the gate's computers hold, and cases needing a remote machine or a vendor account run under a profile of their own inside the same suites. No package holds tests apart: `live-tests` is deleted, and no acceptance package replaces it. A selected case whose prerequisite is missing fails, and no case skips.

Owner instruction of 2026-11-29: a split of tests into live and normal is removed unless a real reason survives. Section [05.5] tests each reason a separate package could rest on, and none survives.

### [05.2]-[NEEDS]

Every test function of `tests`, `live-tests`, `crates/worker/tests`, and `xtask/tests` at 2026-11-29, 544 functions over 1,568 listed cases (`cargo nextest list --workspace --ignore-default-filter --run-ignored all`), classed by the most demanding system each reaches:

| [INDEX] | [NEEDS]                             | [FUNCTIONS] | [WHERE]                                                                                                                                                          |
| :-----: | :---------------------------------- | ----------: | :--------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Nothing past the process and the OS |         348 | 293 of `tests`, the 18 of `here`, the worker's 33, `xtask`'s 4; the engine binary, `/bin/sh`, loopback sockets, ptys, and files count as nothing                 |
|  [02]   | Local tools                         |          78 | `node`, `tsc`, `uv`, `ty`, `rustc`, `dotnet`, `cargo metadata` in 60 of `tests`; `git` in the 17 of `snapshot_equals_git`; npm, pnpm, uv, NuGet in one           |
|  [03]   | Public registries, no credential    |           3 | Anonymous reads of `registry_read_answers_a_pull` against ghcr.io, quay.io, Docker Hub                                                                           |
|  [04]   | Local Docker                        |          75 | 25 of the worker's PostgreSQL store, 8 hand changes, 6 applies, the bases, images, shares, parts, sessions, `up`, and each outer container case                  |
|  [05]   | This Mac's launchd                  |           8 | `launchd_keeps_a_job` 3, `supervisor_carries_out_a_plan` 4, `tend_sweeps_this_computer` 1, which needs Docker too                                                |
|  [06]   | A Lima guest                        |           8 | `baseline_converges`, `docker_installs_on_linux` (its outer and inner case), `guest_starts_under_its_home`, `lima_alone_runs_docker`, `ssh_holds_a_bare_machine` |
|  [07]   | Linux systemd                       |          10 | Inner cases of `systemd_keeps_a_unit`, run inside six distributions' privileged containers by one outer Docker case                                              |
|  [08]   | A remote machine                    |           5 | `ssh_reaches_docker_on_a_machine` 3, `registry_reaches_a_machine` 1, `image_builds_over_grpc` 1, through `ZIRBANA_TRIAL_MACHINE`                                 |
|  [09]   | Vendor credentials                  |           9 | `store_locks_a_unit` 4, `signed_pull_reaches_the_daemon` 2, `registry_read_answers_a_pull` 2, `plan_reads_the_secret_store` 1                                    |

Facts this count settles against the earlier readings:
- `here::` cases reach nothing outside the process: a fake socket, a stand-in `limactl`, loopback probes, and files, and they sat in `live-tests` only because `tests` named every engine crate but `drivers`
- `here/unmanaged.rs` writes and removes files with no manager, so it needs no launchd, and the launchd row of `code-live.md` 05 listing it is corrected here
- `snapshot_equals_git.rs` reaches `git` and `git daemon` on loopback alone
- No case of `tests` needs Docker, a machine, or a vendor; 60 of them need a local runtime or compiler, and every case of `tests/src/commands` runs the engine binary
- Peers keep this split: Omicron's `default-filter = 'all() - package(omicron-live-tests) - package(end-to-end-tests)'` (`.config/nextest.toml:54` at `0e39fae9`) runs CockroachDB and ClickHouse cases in the ordinary run and keeps only deployed-rack tests apart; bollard and testcontainers need Docker in every test, with features choosing transports (`test-architecture.md` 04, 10)

### [05.3]-[FORM]

Suites:
- `tests/<category>/<crate>/` holds `Cargo.toml` (package `zirbana-<crate>-tests`, `[[test]] name = "<crate>" path = "main.rs"`), `main.rs`, case modules by subject, `snapshots/`, and `fixtures/` where its cases read a tree
- Suites exist only for crates holding real cases; no case is added for coverage, and a case stays where it fails for a fault a person could make and no other case fails for it
- Cases driven through the `zirbana` binary sit in the suite of the crate holding the logic they prove, reading the binary through `zirbana-testing-engine`
- Support splits by the toolchain each half builds on, since Cargo's artifact edge builds the nightly engine with whatever `rustc` runs, and a stable `rustc` refuses its feature gates:
  - `tests/support/testing` is `zirbana-testing`, stable Rust and free of engine crates, so the worker suite builds on stable: one home per case, one run label every object carries, one bounded wait on a system's own signal, one prerequisite check failing its case, one error type
  - `tests/support/engine` is `zirbana-testing-engine`, on the engine's nightly over `zirbana-testing`: the engine binary through Cargo's artifact edge, one Docker reach, one Lima stand-in

Need modules:
- A case needing an outside system sits in a module named for it, the innermost module above the case: `docker` (a Docker daemon, a container, a `dind`, or a K3s cluster in Docker), `lima` (a Lima guest), `remote` (a machine on the tailnet), `account` (a vendor account's credentials)
- `inside` holds cases an outer case runs inside a guest or container it made, through the suite binary built for musl Linux and libtest's own filter, and no profile selects it
- Need words (`docker`, `lima`, `remote`, `account`, `inside`) and platform words (`macos`, `linux`) are reserved, naming no subject module, so `test(/(^|::)docker::/)` matches exactly the cases needing Docker
- A case needing two systems sits under the one fewer computers hold: `remote` and `account` over `docker`, `lima` over `docker`
- Cases needing nothing, local tools, launchd, or a public registry sit in their subject module with no need module: every runner holds the tools `mise install` sets, every macOS runner holds launchd, and every runner reaches the public registries
- `#[cfg]` sits on `mod` lines alone: a platform case (launchd, the Mac's Docker endpoints) sits in a `macos` module beneath its subject, `lima` modules take `#[cfg(target_os = "macos")]`, `inside` modules `#[cfg(target_os = "linux")]`, and a feature's cases sit in a module whose `mod` line takes `#[cfg(feature = ..)]`, so no subject module and no snapshot case is gated and no file repeats its `mod` line's choice
- `#[ignore]` leaves the workspace: the ten inner systemd cases and the inner Docker install case become `inside` cases

Prerequisites, services, cleanup:
- Cases check their prerequisites at start, and a missing tool, daemon, guest, machine, or credential fails the selected case
- Disposable services start once per run through nextest setup scripts (`[scripts.setup.*]`, `experimental = ["setup-scripts"]`, which nextest 0.9.152 requires), filtered to the `docker` modules that read them and exporting addresses through `NEXTEST_ENV`, since nextest runs each test in its own process
- The worker suite's PostgreSQL cases read the setup script's server, which keeps the suite free of the engine crates `postgres_store_keeps_its_work.rs:21-26` reaches to start PostgreSQL today
- Databases per case come from SQLx's test facilities, and installation cases run the worker's own installer
- Cleanup runs apart from the feature under test, and a serialization constraint (`sweep`, `threads-required`) goes once the run label isolates the objects its cases share

Conformance and snapshots:
- `tests/fixtures/definitions/<case>/` holds a definition per language beside one reviewed `document.json`, and the `codegen` suite runs `zirbana emit` over each case in all four languages through `insta::glob!`, which walks the folder at run time and reports every failing case
- Conformance needs node, uv, and the .NET SDK, which `mise install` sets, and a missing runtime fails the case
- Generated app files are snapshots, compiled by their language's compiler in the same suite
- Snapshots run under `cargo insta test --check --unreferenced reject` over every suite under each runner's profile; no case of a need module holds a snapshot and no snapshot case is platform-gated, so every profile and platform references every snapshot
- Worker suite runs targeted on stable twice, without features and with `--features postgres`, under `CARGO_RESOLVER_FEATURE_UNIFICATION = "package"`, as `gate:clippy-stable` already sets, and its PostgreSQL cases sit in `postgres::docker`, the `mod postgres` line taking `#[cfg(feature = "postgres")]`; under `hosted-mac` they leave with every `docker` module, so this Mac and the Linux runner run them
- Metrics counts, lexical I/O scans, and checker self-tests stay deleted; the closure rule of section [04.4] runs in `cargo xtask check`

### [05.4]-[SELECTION]

Profiles of `.config/nextest.toml`, each inheriting every key of `default` but its filter:

| [INDEX] | [PROFILE]    | [DEFAULT_FILTER]                                               | [RUNS_ON]                                                                                                              |
| :-----: | :----------- | :------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `default`    | `not test(/(^\|::)(remote\|account\|inside)::/)`               | `mise run gate` on this Mac (Colima's Docker, Lima, launchd) and on the Linux x64 runner (Docker, systemd)             |
|  [02]   | `hosted-mac` | `not test(/(^\|::)(docker\|lima\|remote\|account\|inside)::/)` | The macOS arm64 runner, whose gate row sets `NEXTEST_PROFILE = "hosted-mac"`, as its image holds no Docker and no Lima |
|  [03]   | `remote`     | `test(/(^\|::)remote::/)`                                      | By hand on a computer reaching the machine `ZIRBANA_TRIAL_MACHINE` names                                               |
|  [04]   | `account`    | `test(/(^\|::)account::/)`                                     | By hand with the vendor credentials its cases read; `-E` narrows to one vendor, never the tokens set                   |

- Overrides of today's `live` profile move to `default`, each keyed by module path (`test(/^guest::lima::/)`), with its measured times and test groups (`lima`, `image`) kept
- Runner capability, read on 2026-11-29: `actions/runner-images` `images/macos/macos-26-arm64-Readme.md` lists no Docker, Colima, Lima, or QEMU, and `images/ubuntu/Ubuntu2604-Readme.md` lists Docker Server 29.4.2 and systemd 259.9; nextest's per-platform `default-filter` (an override with `platform`, since 0.9.84) cannot tell this Mac from the hosted Mac, both `aarch64-apple-darwin`, so the hosted row names its profile
- `cargo insta test --test-runner nextest` starts nextest in the environment it inherits, so `NEXTEST_PROFILE` reaches it (inferred from its spawning `cargo nextest run`)

### [05.5]-[PACKAGES]

Each reason a package apart could rest on, tested:

| [INDEX] | [REASON]                         | [FINDING]                                                                                                                                                                                                                                                         | [VERDICT]            |
| :-----: | :------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------- |
|  [01]   | Build-graph closure              | `tests/Cargo.toml` named every engine crate but `drivers`, and `live-tests/Cargo.toml` named `drivers`; a suite per crate names its own crate, so the docker suite names `zirbana-docker` and the edge that split `here::` is gone                                | No package           |
|  [02]   | Engine-free stable worker suite  | `postgres_store_keeps_its_work.rs` reaches `zirbana_catalog`, `zirbana_drivers`, `zirbana_planner` only to start PostgreSQL; a setup script's server leaves the suite naming `zirbana-worker` and `zirbana-testing` alone                                         | No package           |
|  [03]   | Dependency only those cases need | `live-tests`' dev-dependencies `bollard`, `russh`, `redis`, `sqlx`, the S3 client, `oci-spec` are each a dependency of the crate whose suite takes the case (section [04.5]); a suite links nothing its crate's build lacks (inferred for crates not yet written) | No package           |
|  [04]   | Feature unification              | `live-tests` sets `zirbana-worker = { features = ["postgres"] }`, unifying `postgres` into every workspace build; the worker suite's own `postgres` feature forwards it, and the stable pair runs under package unification                                       | No package           |
|  [05]   | Nightly features                 | `live.rs` holds `#![feature(deref_patterns, error_reporter, exit_status_error)]`, which engine suites build under the engine's nightly; `postgres_store_keeps_its_work.rs` holds no feature attribute, so it builds on stable                                     | No package           |
|  [06]   | Run time                         | `nextest.toml` records `engine_binary_arrives` at 415 to 441 s, Lima cases at 40 to 189 s one at a time, member image builds at 30 to 484 s; a package selects nothing a filter does not, and groups and slow limits carry the time in one profile                | No package           |
|  [07]   | Runners lacking a system         | The macOS arm64 runner holds no Docker or Lima, a fact of one computer that the `hosted-mac` profile states                                                                                                                                                       | Profile, no package  |
|  [08]   | Remote machines and accounts     | No runner holds the tailnet machine or the vendor tokens, and vendor cases spend paid resources, which every peer keeps off the ordinary path (`test-architecture.md` 10 row 06)                                                                                  | Profile, same suites |

### [05.6]-[CODE]

| [INDEX] | [CODE]                                                 | [FATE]                                                                                                                                                       |
| :-----: | :----------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `tests/src/*`, `tests/fixtures/*`                      | Kept bodies move by subject into their crate's suite by section [05.8], rows cut to one per partition                                                        |
|  [02]   | `live-tests/*`                                         | Kept bodies move into their crate's suite under need modules by section [05.8]; the package, `live.rs`, and its targets go                                   |
|  [03]   | `crates/worker/tests/*`                                | Move to `tests/background-work/worker`, one case list over both stores, the PostgreSQL cases under `postgres::docker`                                        |
|  [04]   | `xtask/tests/generated.rs`                             | Keep                                                                                                                                                         |
|  [05]   | `.config/nextest.toml` `here::` filter, profile `live` | The four profiles of section [05.4]; `live`'s overrides join `default` keyed by module path; `sweep` and `threads-required` go once run labels isolate cases |
|  [06]   | `.config/mise.toml` `gate:nextest-stable`              | Add `CARGO_RESOLVER_FEATURE_UNIFICATION = "package"`, the suite target `zirbana-worker-tests`, and `--features postgres` in place of `--all-features`        |
|  [07]   | `#[ignore]` on 11 inner cases                          | `inside` modules, their `mod` lines under `#[cfg(target_os = "linux")]`                                                                                      |
|  [08]   | `.github/workflows/gate.yml` macOS arm64 row           | `env: { NEXTEST_PROFILE: hosted-mac }` on its `mise run gate` step                                                                                           |

### [05.7]-[RISKS]

| [INDEX] | [RISK]                                                       | [TRIAL]                                                                              |
| :-----: | :----------------------------------------------------------- | :----------------------------------------------------------------------------------- |
|  [01]   | Setup script's service outlives a killed run                 | Kill a default run mid-case: the run label reaps its containers                      |
|  [02]   | `insta::glob!` hides one language's failure behind another's | Break one Python builder: the run names that case and language                       |
|  [03]   | Gate time on this Mac grows past use                         | Time one `mise run gate` and record each group's wall time beside its override       |
|  [04]   | A subject module takes a need word                           | `cargo nextest list -P hosted-mac` on this Mac names no case reaching Docker or Lima |
|  [05]   | An `inside` case runs on a developer's Linux host            | `cargo nextest list` on Linux under every profile lists no `inside::` case           |

### [05.8]-[MAP]

Every current test file, its destination, and the profile selecting it. Suites are named by crate (`docker` is `tests/containers/docker`), a path `<subject>::<need>` names the module holding the cases, and `hosted-mac` selects every `default` row outside a `docker` or `lima` module. Function counts are from the listing of section [05.2], `resources.rs` recounted after its app-file cases grew.

| [INDEX] | [CURRENT]                                                 | [FUNCTIONS] | [NEEDS]                                                | [SUITE]          | [MODULE]                                                                                                                                                                                                                                                                                     | [SELECTED_BY]             |
| :-----: | :-------------------------------------------------------- | ----------: | :----------------------------------------------------- | :--------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------ |
|  [01]   | `tests/Cargo.toml`, `tests/src/lib.rs`                    |           - | -                                                      | Each             | Each suite's `Cargo.toml` and `main.rs`                                                                                                                                                                                                                                                      | -                         |
|  [02]   | `tests/src/commands.rs`                                   |           - | -                                                      | -                | Deleted, its `mod` lines join `main.rs`                                                                                                                                                                                                                                                      | -                         |
|  [03]   | `tests/src/access.rs`                                     |           5 | Nothing                                                | `docker`         | `access`                                                                                                                                                                                                                                                                                     | `default`                 |
|  [04]   | `tests/src/apps.rs`                                       |           8 | Nothing                                                | `document`       | `apps`                                                                                                                                                                                                                                                                                       | `default`                 |
|  [05]   | `tests/src/bases.rs`                                      |          12 | Nothing 11, `cargo metadata` 1                         | `image`          | `bases`                                                                                                                                                                                                                                                                                      | `default`                 |
|  [06]   | `tests/src/bucket.rs`                                     |           3 | Nothing                                                | `state`          | `bucket`                                                                                                                                                                                                                                                                                     | `default`                 |
|  [07]   | `tests/src/builders.rs`                                   |          20 | `node`, `tsc`, `uv`, `ty` 13, nothing 7                | `codegen`        | `builders`                                                                                                                                                                                                                                                                                   | `default`                 |
|  [08]   | `tests/src/catalog.rs`                                    |           9 | Nothing                                                | `plan`           | `instances`                                                                                                                                                                                                                                                                                  | `default`                 |
|  [09]   | `tests/src/commands/emit.rs`                              |          23 | `node` or `python3` 21, nothing 2                      | `cli`            | `emit`; the fixture glob case to `codegen` `conformance`                                                                                                                                                                                                                                     | `default`                 |
|  [10]   | `tests/src/commands/exec.rs`                              |          10 | `node`                                                 | `deployment`     | `exec`                                                                                                                                                                                                                                                                                       | `default`                 |
|  [11]   | `tests/src/commands/plan.rs`                              |           4 | `node`                                                 | `cli`            | `plan`                                                                                                                                                                                                                                                                                       | `default`                 |
|  [12]   | `tests/src/commands/session.rs`                           |          10 | Nothing                                                | `session`        | `serve`, its one macOS case `serve::macos`                                                                                                                                                                                                                                                   | `default`                 |
|  [13]   | `tests/src/commands/tend.rs`                              |           5 | Nothing, macOS                                         | `supervisor`     | `tend::macos`                                                                                                                                                                                                                                                                                | `default`                 |
|  [14]   | `tests/src/commands/unlock.rs`                            |           3 | `node`                                                 | `cli`            | `unlock`                                                                                                                                                                                                                                                                                     | `default`                 |
|  [15]   | `tests/src/deadline.rs`                                   |           3 | Nothing                                                | `docker`         | `deadline`                                                                                                                                                                                                                                                                                   | `default`                 |
|  [16]   | `tests/src/docker.rs`                                     |          20 | Nothing                                                | `docker`         | `body`; pull and signer cases to `image` `registry`                                                                                                                                                                                                                                          | `default`                 |
|  [17]   | `tests/src/document.rs`                                   |           5 | Nothing                                                | `document`       | `decode`                                                                                                                                                                                                                                                                                     | `default`                 |
|  [18]   | `tests/src/environments.rs`                               |           9 | Nothing                                                | `document`       | `environments`                                                                                                                                                                                                                                                                               | `default`                 |
|  [19]   | `tests/src/executor.rs`                                   |           4 | Nothing                                                | `deployment`     | `walk`                                                                                                                                                                                                                                                                                       | `default`                 |
|  [20]   | `tests/src/files.rs`                                      |           6 | Nothing                                                | `state`          | `file`                                                                                                                                                                                                                                                                                       | `default`                 |
|  [21]   | `tests/src/guest.rs`                                      |           7 | Nothing                                                | `docker`         | `guest`                                                                                                                                                                                                                                                                                      | `default`                 |
|  [22]   | `tests/src/homes.rs`                                      |           3 | Nothing                                                | `plan`           | `homes`                                                                                                                                                                                                                                                                                      | `default`                 |
|  [23]   | `tests/src/identity.rs`                                   |           6 | Nothing                                                | `document`       | `identity`                                                                                                                                                                                                                                                                                   | `default`                 |
|  [24]   | `tests/src/instances.rs`                                  |           6 | Nothing                                                | `plan`           | `instances`                                                                                                                                                                                                                                                                                  | `default`                 |
|  [25]   | `tests/src/keep.rs`                                       |           7 | Nothing                                                | `document`       | `keep`                                                                                                                                                                                                                                                                                       | `default`                 |
|  [26]   | `tests/src/launchd.rs`                                    |           4 | Nothing                                                | `supervisor`     | `launchd`                                                                                                                                                                                                                                                                                    | `default`                 |
|  [27]   | `tests/src/local.rs`                                      |           7 | Nothing                                                | `document`       | `local`                                                                                                                                                                                                                                                                                      | `default`                 |
|  [28]   | `tests/src/machine.rs`                                    |           1 | Nothing                                                | `machine`        | `baseline`                                                                                                                                                                                                                                                                                   | `default`                 |
|  [29]   | `tests/src/members.rs`                                    |           2 | Nothing                                                | `document`       | `members`                                                                                                                                                                                                                                                                                    | `default`                 |
|  [30]   | `tests/src/parts.rs`                                      |          11 | Nothing                                                | `docker`         | `parts`                                                                                                                                                                                                                                                                                      | `default`                 |
|  [31]   | `tests/src/placement.rs`                                  |           6 | Nothing                                                | `plan`           | `placement`                                                                                                                                                                                                                                                                                  | `default`                 |
|  [32]   | `tests/src/plan.rs`                                       |           6 | Nothing                                                | `plan`           | `text`                                                                                                                                                                                                                                                                                       | `default`                 |
|  [33]   | `tests/src/probe.rs`                                      |           4 | Nothing                                                | `docker`         | `probe`                                                                                                                                                                                                                                                                                      | `default`                 |
|  [34]   | `tests/src/proxy.rs`                                      |           2 | Nothing                                                | `shares`         | `traefik`                                                                                                                                                                                                                                                                                    | `default`                 |
|  [35]   | `tests/src/registry.rs`                                   |          19 | Nothing                                                | `image`          | `registry`                                                                                                                                                                                                                                                                                   | `default`                 |
|  [36]   | `tests/src/resolver.rs`                                   |           4 | Nothing                                                | `plan`           | `resolution`                                                                                                                                                                                                                                                                                 | `default`                 |
|  [37]   | `tests/src/resources.rs`                                  |          22 | `node`, `python`, `tsc`, `rustc`, `dotnet`, or nothing | `codegen`        | `resources`                                                                                                                                                                                                                                                                                  | `default`                 |
|  [38]   | `tests/src/routes.rs`                                     |           5 | Nothing                                                | `plan`           | `routes`                                                                                                                                                                                                                                                                                     | `default`                 |
|  [39]   | `tests/src/secrets.rs`                                    |           1 | Nothing                                                | `plan`           | `secrets`                                                                                                                                                                                                                                                                                    | `default`                 |
|  [40]   | `tests/src/session.rs`                                    |           5 | Nothing                                                | `session`        | `labels`                                                                                                                                                                                                                                                                                     | `default`                 |
|  [41]   | `tests/src/shares.rs`                                     |          10 | Nothing                                                | `shares`         | `postgres`                                                                                                                                                                                                                                                                                   | `default`                 |
|  [42]   | `tests/src/spellings.rs`                                  |           3 | Nothing                                                | `document`       | `spellings`                                                                                                                                                                                                                                                                                  | `default`                 |
|  [43]   | `tests/src/store.rs`                                      |          10 | Nothing                                                | `state`          | `record`                                                                                                                                                                                                                                                                                     | `default`                 |
|  [44]   | `tests/src/supervisor.rs`                                 |          16 | Nothing                                                | `supervisor`     | `plan`                                                                                                                                                                                                                                                                                       | `default`                 |
|  [45]   | `tests/src/systemd.rs`                                    |           5 | Nothing                                                | `supervisor`     | `systemd`                                                                                                                                                                                                                                                                                    | `default`                 |
|  [46]   | `tests/src/tend.rs`                                       |          12 | Nothing                                                | `supervisor`     | `tend`                                                                                                                                                                                                                                                                                       | `default`                 |
|  [47]   | `tests/src/users.rs`                                      |           5 | Nothing                                                | `shares`         | `valkey`, `seaweedfs`                                                                                                                                                                                                                                                                        | `default`                 |
|  [48]   | `tests/src/variables.rs`                                  |           5 | Nothing                                                | `plan`           | `values`                                                                                                                                                                                                                                                                                     | `default`                 |
|  [49]   | `tests/src/vendors.rs`                                    |           3 | Nothing                                                | `document`       | `vendors`                                                                                                                                                                                                                                                                                    | `default`                 |
|  [50]   | `tests/src/work.rs`                                       |           3 | Nothing                                                | `deployment`     | `work`                                                                                                                                                                                                                                                                                       | `default`                 |
|  [51]   | `tests/src/snapshots/*.snap` (131)                        |           - | -                                                      | Each             | `snapshots/` of the suite its case joins: `bases-*` `image`, `guest-file` `docker`, `launchd-*` and `systemd-*` `supervisor`, `plan-*` `plan`, `proxy-buckets` `shares`, `proxy-fronts` `docker`, and the 100 app-file snapshots `resources.rs` writes (`<case>-<app>-<language>`) `codegen` | -                         |
|  [52]   | `tests/fixtures/definitions/`, `tsconfig.json`            |           - | -                                                      | Shared           | Stays at `tests/fixtures`, read by `codegen` and `document`, built by `tsc --build tests/fixtures`                                                                                                                                                                                           | -                         |
|  [53]   | `tests/fixtures/resources/`                               |           - | -                                                      | -                | Deleted: app files are `codegen` snapshots                                                                                                                                                                                                                                                   | -                         |
|  [54]   | `tests/fixtures/bases/`, `tests/fixtures/store/`          |           - | -                                                      | `image`, `state` | `fixtures/bases`, `fixtures/store`                                                                                                                                                                                                                                                           | -                         |
|  [55]   | `live-tests/Cargo.toml`, `live-tests/tests/live.rs`       |           - | -                                                      | -                | Deleted with the package                                                                                                                                                                                                                                                                     | -                         |
|  [56]   | `live-tests/tests/support.rs`                             |           - | -                                                      | `tests/support`  | `zirbana-testing` and `zirbana-testing-engine`                                                                                                                                                                                                                                               | -                         |
|  [57]   | `live-tests/tests/here.rs`                                |           6 | Nothing                                                | `docker`         | `endpoint` 3, `guest` 3                                                                                                                                                                                                                                                                      | `default`                 |
|  [58]   | `live-tests/tests/here/answered.rs`                       |          10 | Nothing                                                | `docker`         | `probe`                                                                                                                                                                                                                                                                                      | `default`                 |
|  [59]   | `live-tests/tests/here/unmanaged.rs`                      |           2 | Nothing, macOS                                         | `supervisor`     | `unmanaged::macos`                                                                                                                                                                                                                                                                           | `default`                 |
|  [60]   | `live-tests/tests/snapshot_equals_git.rs`                 |          17 | `git`                                                  | `image`          | `snapshot`                                                                                                                                                                                                                                                                                   | `default`                 |
|  [61]   | `live-tests/tests/engine_binary_arrives.rs` and tree      |           2 | npm, pnpm, uv, NuGet 1; Docker 1                       | `cli`            | `packages`, `packages::docker`; tree to `fixtures/packages`                                                                                                                                                                                                                                  | `default`                 |
|  [62]   | `live-tests/tests/registry_read_answers_a_pull.rs`        |           6 | Public registries 3, Docker 1, credentials 2           | `image`          | `registry`, `registry::docker`, `registry::account`                                                                                                                                                                                                                                          | `default`, `account`      |
|  [63]   | `live-tests/tests/apply_brings_docker_to_local.rs`        |           6 | Docker                                                 | `deployment`     | `apply::docker`                                                                                                                                                                                                                                                                              | `default`                 |
|  [64]   | `live-tests/tests/bases_build_an_app.rs` and tree         |           6 | Docker                                                 | `image`          | `bases::docker`; tree to `fixtures/bases`                                                                                                                                                                                                                                                    | `default`                 |
|  [65]   | `live-tests/tests/database_share_holds_its_grants.rs`     |           2 | Docker                                                 | `shares`         | `postgres::docker`                                                                                                                                                                                                                                                                           | `default`                 |
|  [66]   | `live-tests/tests/docker_answers_at_the_named_version.rs` |           1 | Docker                                                 | `docker`         | `endpoint::docker`                                                                                                                                                                                                                                                                           | `default`                 |
|  [67]   | `live-tests/tests/fixture_gives_each_test_a_database.rs`  |           3 | Docker                                                 | `session`        | `fixtures::docker`                                                                                                                                                                                                                                                                           | `default`                 |
|  [68]   | `live-tests/tests/image_builds_over_grpc.rs`              |           4 | Docker 3, remote machine 1                             | `image`          | `solve::docker`, `solve::remote`                                                                                                                                                                                                                                                             | `default`, `remote`       |
|  [69]   | `live-tests/tests/member_image_reaches_one_digest.rs`     |           5 | Docker                                                 | `image`          | `member::docker`                                                                                                                                                                                                                                                                             | `default`                 |
|  [70]   | `live-tests/tests/parts_start_under_up.rs`                |           2 | Docker                                                 | `deployment`     | `parts::docker`                                                                                                                                                                                                                                                                              | `default`                 |
|  [71]   | `live-tests/tests/plan_sees_a_hand_change.rs`             |           8 | Docker                                                 | `docker`         | `observation::docker`                                                                                                                                                                                                                                                                        | `default`                 |
|  [72]   | `live-tests/tests/postgres_image_holds_its_extensions.rs` |           2 | Docker                                                 | `image`          | `member::docker`                                                                                                                                                                                                                                                                             | `default`                 |
|  [73]   | `live-tests/tests/postgres_store_keeps_its_work.rs`       |          25 | Docker                                                 | `worker`         | `postgres::docker`, `mod postgres` under `#[cfg(feature = "postgres")]`                                                                                                                                                                                                                      | `default`                 |
|  [74]   | `live-tests/tests/queue_share_sends_once.rs`              |           1 | Docker                                                 | `shares`         | `queue::docker`                                                                                                                                                                                                                                                                              | `default`                 |
|  [75]   | `live-tests/tests/ready_holds_until_the_probe_passes.rs`  |           1 | Docker                                                 | `docker`         | `probe::docker`                                                                                                                                                                                                                                                                              | `default`                 |
|  [76]   | `live-tests/tests/session_outlives_its_caller.rs`         |           2 | Docker                                                 | `session`        | `reaping::docker`                                                                                                                                                                                                                                                                            | `default`                 |
|  [77]   | `live-tests/tests/shares_of_valkey_and_seaweedfs.rs`      |           3 | Docker                                                 | `shares`         | `valkey::docker`, `seaweedfs::docker`                                                                                                                                                                                                                                                        | `default`                 |
|  [78]   | `live-tests/tests/traffic_renews_a_deadline.rs`           |           1 | Docker                                                 | `docker`         | `deadline::docker`                                                                                                                                                                                                                                                                           | `default`                 |
|  [79]   | `live-tests/tests/up_serves_an_app.rs`                    |           1 | Docker                                                 | `deployment`     | `up::docker`                                                                                                                                                                                                                                                                                 | `default`                 |
|  [80]   | `live-tests/tests/systemd_keeps_a_unit.rs` and tree       |          11 | Docker 1, Linux systemd 10                             | `supervisor`     | `systemd::docker`, `systemd::inside`; tree to `fixtures/systemd`                                                                                                                                                                                                                             | `default`, its outer case |
|  [81]   | `live-tests/tests/launchd_keeps_a_job.rs`                 |           3 | launchd, macOS                                         | `supervisor`     | `launchd::macos`                                                                                                                                                                                                                                                                             | `default`                 |
|  [82]   | `live-tests/tests/supervisor_carries_out_a_plan.rs`       |           4 | launchd, macOS                                         | `supervisor`     | `launchd::macos`                                                                                                                                                                                                                                                                             | `default`                 |
|  [83]   | `live-tests/tests/tend_sweeps_this_computer.rs`           |           1 | launchd and Docker, macOS                              | `supervisor`     | `tend::macos::docker`                                                                                                                                                                                                                                                                        | `default`                 |
|  [84]   | `live-tests/tests/baseline_converges.rs`                  |           1 | Lima, macOS                                            | `machine`        | `baseline::lima`                                                                                                                                                                                                                                                                             | `default`                 |
|  [85]   | `live-tests/tests/docker_installs_on_linux.rs`            |           2 | Lima 1, inside its guest 1                             | `docker`         | `access::lima`, `access::inside`                                                                                                                                                                                                                                                             | `default`, its outer case |
|  [86]   | `live-tests/tests/guest_starts_under_its_home.rs`         |           2 | Lima, macOS                                            | `docker`         | `guest::lima`                                                                                                                                                                                                                                                                                | `default`                 |
|  [87]   | `live-tests/tests/lima_alone_runs_docker.rs`              |           2 | Lima, macOS                                            | `docker`         | `guest::lima`                                                                                                                                                                                                                                                                                | `default`                 |
|  [88]   | `live-tests/tests/ssh_holds_a_bare_machine.rs`            |           1 | Lima, macOS                                            | `ssh`            | `connection::lima`                                                                                                                                                                                                                                                                           | `default`                 |
|  [89]   | `live-tests/tests/ssh_reaches_docker_on_a_machine.rs`     |           3 | Remote machine                                         | `ssh`            | `connection::remote`                                                                                                                                                                                                                                                                         | `remote`                  |
|  [90]   | `live-tests/tests/registry_reaches_a_machine.rs`          |           1 | Remote machine                                         | `image`          | `registry::remote`                                                                                                                                                                                                                                                                           | `remote`                  |
|  [91]   | `live-tests/tests/signed_pull_reaches_the_daemon.rs`      |           2 | Credentials, Docker                                    | `image`          | `registry::account`                                                                                                                                                                                                                                                                          | `account`                 |
|  [92]   | `live-tests/tests/store_locks_a_unit.rs`                  |           4 | Credentials, Docker                                    | `state`          | `bucket::account`                                                                                                                                                                                                                                                                            | `account`                 |
|  [93]   | `live-tests/tests/plan_reads_the_secret_store.rs`         |           1 | Credentials, Docker                                    | `vendors`        | `secrets::account`                                                                                                                                                                                                                                                                           | `account`                 |
|  [94]   | `crates/worker/tests/main.rs`                             |           - | -                                                      | `worker`         | `main.rs`                                                                                                                                                                                                                                                                                    | -                         |
|  [95]   | `crates/worker/tests/decisions.rs`                        |           8 | Nothing                                                | `worker`         | `decisions`                                                                                                                                                                                                                                                                                  | `default`                 |
|  [96]   | `crates/worker/tests/memory.rs`                           |           8 | Nothing                                                | `worker`         | `memory`                                                                                                                                                                                                                                                                                     | `default`                 |
|  [97]   | `crates/worker/tests/messages.rs`, `messages/` (15)       |           9 | Nothing                                                | `worker`         | `messages`, `fixtures/messages`                                                                                                                                                                                                                                                              | `default`                 |
|  [98]   | `crates/worker/tests/task.rs`                             |           8 | Nothing                                                | `worker`         | `task`                                                                                                                                                                                                                                                                                       | `default`                 |
|  [99]   | `xtask/tests/generated.rs`                                |           4 | Nothing                                                | `xtask`          | Kept in place                                                                                                                                                                                                                                                                                | `default`                 |

## [06]-[WORKER_CORE]

### [06.1]-[DECISION]

Worker keeps PostgreSQL as its one durable store and its own PostgreSQL I/O, moves every decision into one sans-I/O machine its driver task runs, fences every mutation by a per-delivery token and an unexpired deadline, batches independent mutations through set-based SQL returning one outcome per row, owns its migrations, installer, and mover, and keeps `serde` messages whose description `codegen` generates for every language.

### [06.2]-[FORM]

- Decisions form one machine: events in (`Asked { slots }`, `Answered { call, result }`, `Tick { now }`, `Cancelled { delivery }`, `ShutdownAsked`), commands out (`Lease { count }`, `Renew { deliveries }`, `Complete { completions }`, `Fire { slot }`, `Wait { until }`), `now` always a value; `task.rs` is the driver that runs each command and feeds its answer back
- One lease identity type `{ id, delivery, attempt }`, the `Lease` of `messages.rs`, replaces the `(String, String)` and `(String, String, u64)` tuples, and a cancel names its delivery
- Fenced mutations require a non-null delivery token and an unexpired deadline, stated as schema invariants, so no null comparison decides a fence
- Batched renewals and completions run as conditional set-based statements over `unnest` with `FOR UPDATE SKIP LOCKED` and a bounded `SET LOCAL lock_timeout`, returning `Applied`, `Busy`, or `Lost` per delivery, so a handler's open `zirbana.step` transaction stalls no other lease and one lapsed lease rolls back no sibling (River's completer)
- Renewals take priority over other store calls when their deadline nears
- Polls reserve capacity before leasing, counting requests, buffered deliveries, and active handlers; a zero-capacity poll still receives cancellation and shutdown, and capacity returns when a handler settles (Temporal's poll buffer)
- Dropped polls close their receiver, then take any pending message (`tokio` `oneshot.rs:888-896`)
- Store-authoritative lease expiry covers running and buffered deliveries; a lost lease ends that delivery's authority, and later context calls on it fail
- Durable steps record each operation's identity at first call, waits included, with pending and completed outcomes explicit; completion consumes the whole earlier journal, and a run binds to its code version, so divergent replay fails (Restate `journal.rs:821-861`)
- Stream groups keep the group lease for cursor ownership and issue a fresh delivery token per entry attempt; acknowledge, park, and retry check group lease, position, delivery, and deadline, park and advance commit together, and a retention gap is reported
- Transfers fingerprint the whole send record (destination, operation identity, normalized values) with PostgreSQL's digest, conflicts are never retired as delivered, and restore suspends transfer until receipt positions reconcile
- Transactional sends and checkpoints are one SQL function contract run on the application's own connection and transaction, with language wrappers generated from it; a pooled send commits on its own
- Schedules key each occurrence by schedule identity and UTC instant, waits measure on monotonic time, calendar slots resample wall time, and the 400-year cron shift goes
- Admission and batch sizes are bounded by whole message cost
- Messages take DESIGN 11.3's names (Poll, Work, Cancel, Shutdown, Send, Stop, Step, Sleep, Wait, Emit, Key), derive `serde` with `Box<RawValue>` payloads and `MapPreventDuplicates` headers, and derive `JsonSchema` behind the optional dependency's own `schemars` feature, which `xtask` turns on for `codegen`
- Language bindings suspend and cancel through each language's structured cancellation, so handlers unwind and release resources, never through a promise left pending
- SQLSTATE decodes once into a typed code, `ZW001` to `ZW005` and the transient classes as variants
- Migrations are SQLx `migrate!` scripts under one worker-owned installer on a direct connection, never through transaction-mode PgBouncer; the engine's installer calls it, and workers accept every schema version from their minimum to their own, revalidated after reconnect
- One independently written case list runs over `memory()` and PostgreSQL (duroxide `provider_validation`), the memory store holding the same deliveries, deadlines, and fences, with PostgreSQL-only cases for transactions, recovery, and migration

### [06.3]-[CODE]

| [INDEX] | [CODE]                                                                       | [FATE]                                                                                                             |
| :-----: | :--------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------- |
|  [01]   | `migrations/`, which replaced `src/postgres.sql`                             | Keep relations; rebuild fences, batch calls, step journal, stream deliveries, transfer fingerprints, schedule keys |
|  [02]   | `src/decisions.rs`                                                           | Rebuild as the machine; delete `renewals` and the 400-year shift                                                   |
|  [03]   | `src/task.rs`                                                                | Rebuild as the driver; close-then-take on dropped polls, keep the clock                                            |
|  [04]   | `src/{messages,error,memory}.rs`                                             | Rebuild to DESIGN 11.3 and 11.8, the memory store with real leases                                                 |
|  [05]   | `src/postgres.rs` installer, which `drivers/src/share/postgres.rs` now calls | One installer over SQLx's migrator with the schema-version range, called by `shares`                               |
|  [06]   | `src/lib.rs` re-exports of `croner` and `jiff`                               | Delete                                                                                                             |

### [06.4]-[RISKS]

| [INDEX] | [RISK]                                   | [TRIAL]                                                                                                            |
| :-----: | :--------------------------------------- | :----------------------------------------------------------------------------------------------------------------- |
|  [01]   | Open handler transaction stalls renewals | Handler holds `zirbana.step` longer than a whole lease while 50 leases renew: none lapses, its own reads `Busy`    |
|  [02]   | Lapsed lease aborts a batch              | One lapsed delivery among 50 completions: 49 `Applied`, one `Lost`                                                 |
|  [03]   | Replay diverges unseen                   | Step order changed between runs fails the run naming the first differing operation                                 |
|  [04]   | Migration stops running workers          | Workers of version N run while N+1's migration applies, and a worker below the minimum refuses                     |
|  [05]   | Bindings leak an abandoned handler       | Repeated suspension, cancellation, and shutdown through the Node, Python, and .NET bindings release every resource |

## [07]-[TOOLING]

### [07.1]-[DECISION]

Tools enter where each replaces hand code a crate, generator, spec, or compiler states, and leave where the foundations above remove their reader; every addition is proven on the resolved feature graph and both musl links, not on its manifest.

### [07.2]-[ENTER]

| [INDEX] | [TOOL]                                                                         | [REPLACES]                                                                                   |
| :-----: | :----------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------- |
|  [01]   | `aws-sdk-cloudcontrol` and the AWS crates the matrix names                     | CloudFormation lifecycle by hand                                                             |
|  [02]   | `aws-sdk-s3`, `aws-sdk-iam`                                                    | `rusty-s3` and the hand S3 transport and XML of `bucket.rs` and `seaweedfs.rs`               |
|  [03]   | `google-cloud-*` crates the matrix names                                       | Google calls by hand                                                                         |
|  [04]   | `azure_identity`                                                               | Azure tokens by hand                                                                         |
|  [05]   | `kube`, `k8s-openapi`                                                          | `cluster` driver ARCHITECTURE 02.2 names and no crate holds                                  |
|  [06]   | `resend-rs`, `rustls-tls`, defaults off                                        | Resend client by hand                                                                        |
|  [07]   | openapi-generator, with its JVM, pinned in `.config/mise.toml`                 | `drivers/src/secrets.rs`, `providers/src/digitalocean.rs` lists, every OpenAPI vendor client |
|  [08]   | Redocly CLI, pinned in the pnpm workspace                                      | Operation selection, unused-component pruning, and multi-file bundling by hand               |
|  [09]   | `protoc`, pinned in `.config/mise.toml`, and `prost-reflect` with defaults off | Google proto annotations read by hand                                                        |
|  [10]   | `json-patch`                                                                   | Spec corrections edited into vendor files by hand                                            |
|  [11]   | `reqwest`, defaults off, `rustls` with `aws-lc-rs`                             | `drivers/src/fetch.rs`'s redirect loop, `store/src/exchange.rs`                              |
|  [12]   | `governor`                                                                     | Per-account vendor rate limits by hand                                                       |
|  [13]   | `plist`                                                                        | `planner/src/supervisor/launchd.rs:109-221` XML escaping and property-list parsing           |
|  [14]   | SQLx `migrate` feature                                                         | Hand installers of the worker and the engine                                                 |
|  [15]   | insta `glob` feature                                                           | Hand loop over fixture cases                                                                 |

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

| [INDEX] | [RISK]                                                | [TRIAL]                                                                           |
| :-----: | :---------------------------------------------------- | :-------------------------------------------------------------------------------- |
|  [01]   | JVM, Redocly, and `protoc` break the gate's one setup | `mise run gate` on a fresh clone of this Mac and of CI                            |
|  [02]   | `plist` decodes a launchd value unlike launchd        | Every property list Zirbana writes, loaded by `launchctl bootstrap` and read back |

## [08]-[GAPS]

First-release scope holds areas no foundation above decides, each settled in its DESIGN subject file and attacked by the same adversary pair before its crates exist: identity, regions and residency, compute beyond containers and machines, the remaining stores, gateways, delivery, relay and the integrations runtime, observation, hardening, and data movement.

Crate homes the areas take, so no subject file adds a crate the tree lacks:
- Relay: `crates/integrations/relay`, read by `cli` alone and run as `zirbana relay` from the engine copy each machine holds, a daemon under `'machine'` and a workload under `'cluster'` that `deployment` renders from the resolved backend with no edge to it
- Gateways: `crates/integrations/gateway`, read by `cli` alone and run as `zirbana gateway`, rendered by `deployment` as the relay is
- Delivery: no crate of its own; `codegen` writes the consumer's CI workflow and its lock, releases are operations of `deployment`'s graph (`Gate`, `Cutover` with the drain of long-lived connections, rollback to a release `state` records), and drift is the workflow's scheduled `plan`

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

| [INDEX] | [POINT]                      | [CODEX]                                         | [ANTIGRAVITY]                                      | [DECISION]                                                     | [EVIDENCE]                                                                                                                                        |
| :-----: | :--------------------------- | :---------------------------------------------- | :------------------------------------------------- | :------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------ |
|  [01]   | Description derive           | `schemars` projection, typed roles at fields    | `zirbana-describe` over `serde_derive_internals`   | Codex                                                          | `schemars_derive-1.2.3` already builds its AST from `serde_derive_internals` 0.30.0; probe showed defaults, renames, tags, field roles in process |
|  [02]   | Shared value crate           | Delete, distribute                              | `values`                                           | Codex, contents into `document`                                | `values` holds identities, measures, keep, refusals, codecs, the `types` objection again; every consumer takes it with `document`                 |
|  [03]   | `catalog`, vendor options    | Into `document`                                 | Separate crates under `declaration`                | Codex                                                          | Rasm [04]: crates every consumer takes together are one; no consumer takes them without `document`                                                |
|  [04]   | Generator crate name         | `codegen`                                       | `generation`                                       | `codegen`                                                      | Pulumi `pkg/codegen`, Dagger `cmd/codegen`; `generation` names state generations in this workspace                                                |
|  [05]   | Consumer-facing category     | `interface` with `session`, `cli`               | `declaration`, `cli` and `worker` at `crates/`     | Codex                                                          | Rasm [03]: a folder holds categories or packages, never both; SHAPE 01 planes group the four                                                      |
|  [06]   | Resolution                   | Folded into `plan`                              | Separate pure crate                                | Codex                                                          | Both close over `document` alone, so no closure is saved; Rasm [04] refuses a split for size                                                      |
|  [07]   | System bodies and walk       | Typed contracts in `plan`, walk in `deployment` | Trait in `plan`, systems implement, walk in `plan` | Unit `Kind` in `plan`, bodies in systems, walk in `deployment` | Rasm [13]: each concept whole on one side; walk in `plan` cycles with `state`; Kubernetes dry-run is an observation, so no trait                  |
|  [08]   | Share procedures             | `reconciliation/parts`                          | `integration/shares`                               | `reconciliation/shares`                                        | DESIGN 1121, 1190 name the share procedure; `parts` is broad over one kind; integrations are vendors                                              |
|  [09]   | Bucket bootstrap             | Stable identity, no exemption                   | `state`'s own call or a layer above                | `deployment`, no exemption                                     | `state` opening a handed bucket breaks the `state`-`vendors` cycle                                                                                |
|  [10]   | HTTP layer                   | `reqwest` at each owner, no crate               | `http` crate over `hyper` with retries             | Codex                                                          | CLAUDE.md refuses wrappers; Google, Resend, and generated clients bring `reqwest`; one retry owner per operation                                  |
|  [11]   | Worker category              | `background-work/{worker,worker-c}`             | `crates/worker`, `crates/worker-c`                 | Codex                                                          | Rasm [03] forbids packages beside categories; ARCHITECTURE states `worker-c` for any C caller                                                     |
|  [12]   | Spec selection               | Redocly `filter-in`, `bundle`                   | Generator `FILTER`, pre-bundled specs              | Codex                                                          | `FILTER` marks operations internal while models keep the whole component graph; Redocly bundles ARM's `$ref`s too                                 |
|  [13]   | Lifecycle of OpenAPI vendors | Typed Rust per kind                             | Speakeasy extensions added by patch                | Codex                                                          | Speakeasy documents the extensions for Terraform provider generation; owner refuses Terraform's ecosystem                                         |
|  [14]   | Proto descriptors            | Official `protoc`, `prost-reflect`              | `protox` in `xtask`, `miette` wrapped              | Codex                                                          | `protox` 0.10.0 needs `miette` outright; `prost-reflect` 0.16.5 holds it optional; librarian pins `protoc`                                        |
|  [15]   | Generator in the gate        | Regenerate and compare                          | Hash stamp, no JVM in the gate                     | Codex                                                          | One mechanism per concern; `xtask check` regenerates `codegen` output already; mise pins dotnet and node the same way                             |
|  [16]   | Generated client library     | `reqwest`, templates customized                 | `library=hyper` preferred                          | Codex                                                          | `reqwest` is in the binary through Google and Resend either way                                                                                   |
|  [17]   | Resend client                | Official SDKs first                             | Generate from `resend-openapi`                     | `resend-rs`                                                    | crates.io lists `resend/resend-rust`; owner order puts the official SDK before a spec                                                             |
|  [18]   | S3 client                    | `aws-sdk-s3`                                    | `rusty-s3`                                         | Codex                                                          | `rusty-s3` is sans-I/O and Zirbana hand-writes transport and XML around it; R2 documents the AWS SDK                                              |
|  [19]   | TypeScript configuration     | `jsonc-parser` and hand resolution              | `tsc --showConfig`                                 | Codex                                                          | Trial: `--showConfig` reports no configuration error and drops an empty `files`; the hand form gets every placement and refusal row right         |
|  [20]   | Acceptance package           | `tests/acceptance`, native target               | `tests/live`, `libtest-mimic`                      | Neither: no package apart                                      | Owner instruction of 2026-11-29; section [05.5] finds no reason a package rests on                                                                |
|  [21]   | Cross-language fixtures      | All four languages required                     | `libtest-mimic` over the corpus                    | `insta::glob!`, all four required                              | `insta-1.49.0/src/glob.rs` walks at run time and counts failures; `rstest` `#[files]` misses new files (STANDARD 03)                              |
|  [22]   | Profile names                | Host and cloud, unnamed                         | `live-local`, `live-cloud`                         | `remote`, `account`, `hosted-mac`                              | Need words of section [05.3]; one runner image lacks Docker and Lima                                                                              |
|  [23]   | Missing prerequisite         | Fails the selected run                          | Fails, but vendor tokens filter cases              | Codex                                                          | Filtering by token presence is Aspire's silent skip (`test-architecture.md` 191)                                                                  |
|  [24]   | Shared database server       | Outside test processes                          | Per binary                                         | Nextest setup script                                           | Probe: nextest 0.9.152 setup script exported a value to a test through `NEXTEST_ENV`                                                              |
|  [25]   | Worker migrations            | SQLx migrator                                   | Hand scripts, minimum version                      | SQLx migrator, minimum version kept                            | `migrator.rs:158-183` holds order, checksums, advisory lock; rolling deploys need the version range                                               |
|  [26]   | Worker message description   | `xtask` supplies metadata                       | `Describe` behind a feature                        | `JsonSchema` behind the `schemars` feature                     | Decision [01]; Cargo names an optional dependency's feature by the dependency                                                                     |
|  [27]   | Live records stored          | Last-applied fields stored                      | Silent                                             | Codex                                                          | DESIGN 3435-3442: a copied label proves no equal configuration                                                                                    |
|  [28]   | Kubernetes placement         | Kubernetes schedules, engine observes           | Same requirements, capacity tables                 | Both                                                           | Spread constraints bound feasibility and fix no node                                                                                              |

Review of the governing documents, 2026-11-29, one Codex and one Antigravity reader: findings both made are applied in place, and points one raised or they split on are decided here:

| [INDEX] | [POINT]                     | [CODEX]                                             | [ANTIGRAVITY]                        | [DECISION]                                                                   | [EVIDENCE]                                                                                                               |
| :-----: | :-------------------------- | :-------------------------------------------------- | :----------------------------------- | :--------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Acceptance package          | `tests/acceptance` restored                         | Need modules and profiles            | Need modules and profiles                                                    | Owner ruling: one mirrored suite per crate, no separate test package, a missing prerequisite fails                       |
|  [02]   | Test support                | Each suite owns its artifact edge                   | Split or feature                     | Split by toolchain: `zirbana-testing`, `zirbana-testing-engine`              | The artifact edge (`Cargo.toml:20`, `bindeps`) builds the nightly engine under whatever `rustc` runs                     |
|  [03]   | Platform cases              | Silent                                              | Apart from snapshot cases            | `macos` modules, `#[cfg]` on `mod` lines alone                               | `launchd-*.snap` cases sit beside macOS cases in `launchd`, and Linux runs `--unreferenced reject`                       |
|  [04]   | Engine folder layout        | Home as values, each system its paths               | `plan` or `document`                 | `plan`                                                                       | `folder.rs` is pure and read by five systems; one layout enum keeps it whole                                             |
|  [05]   | `tend`                      | Each system's part, composed in `deployment`        | `deployment`                         | Codex                                                                        | `tend.rs:25-175` reads Docker objects, daemons, logs, snapshots, and roots                                               |
|  [06]   | Host words                  | `Scope`, `Supervisor` in `document`, `Os` in `plan` | Each in `document`                   | Antigravity                                                                  | `ssh` reads `Scope` and `docker` reads `Os`, and neither reads `plan` for a word                                         |
|  [07]   | App file effects            | `deployment`, reading `codegen`                     | `deployment` or `cli`                | Codex                                                                        | `cli` stays a thin entry, and `deployment` composes every other effect                                                   |
|  [08]   | Reach of `shares`           | Reads `docker`, a Kubernetes route                  | Reads `docker`, `ssh`, `worker`      | Reads `worker` alone                                                         | `traefik.rs` and `postgres.rs` use Docker to read, write, and signal a file, a `docker` kind; one opener per endpoint    |
|  [09]   | Pinned downloads            | `docker` owns Lima, `machine` its baseline          | `hyper` kept over streams            | Both                                                                         | `guest.rs:52-53` and `access.rs:39` fetch for `docker`; `supervisor.rs:76` and `registry.rs:77` speak HTTP over a stream |
|  [10]   | Name `relay`                | Silent                                              | Fails `writing:names`                | Kept                                                                         | Refused names are product identities; a relay is the field's part (SMTP and webhook relays), and BRIEF names it          |
|  [11]   | Edges of `relay`            | Its client and SDK edges                            | Clients and `worker`                 | `document`, `worker`, clients, official SDKs; `cli` alone reads it           | It runs as `zirbana relay` from the engine copy a machine already holds, so it ships as no second artifact               |
|  [12]   | Generated clients and gate  | Silent                                              | Excluded, or every template          | Generator layout, own `[lints]`, `rustfmt` at generation, `dylint --exclude` | Trial: module names fail `non_snake_case`; the `rust` target fixes `src/`                                                |
|  [13]   | Description defaults        | Silent                                              | `Serialize` on defaulted types       | Antigravity                                                                  | `schema_exprs.rs:714`, `_private/mod.rs:183-197`                                                                         |
|  [14]   | Builder modules             | Silent                                              | Typed value, or the payload's module | Typed `Module` value                                                         | `module_path!()` in an attribute expands in its enum's module, and a module path is text                                 |
|  [15]   | Key links                   | Silent                                              | Typed reference to a field           | One `KeySet` enum at both ends                                               | `Role::Key("needs")` and `Role::Key("settings")` name fields of the app as text                                          |
|  [16]   | Graph enum name             | `ResourceKind`                                      | Disambiguated                        | `ResourceKind`, and `StateUnit` beside it                                    | `types/src/identity.rs:26` holds `Kind`; `catalog/src/lib.rs:127` and systemd hold `Unit`                                |
|  [17]   | Category `compute`          | Overlaps `hosts`                                    | Silent                               | `containers`                                                                 | BRIEF's Compute lists machines and daemons, which sit in `hosts`                                                         |
|  [18]   | State bootstrap             | Separate store, independent inputs                  | Silent                               | Inputs from the run's environment, bucket at the hosted form `forms` names   | `slots.rs:69-74` refuses machines with no hosted object form; a store credential inside the store cycles                 |
|  [19]   | Journal recovery            | Entry ids, `Unresolved`, takeover, read claims      | Silent                               | Codex                                                                        | Stops between write and acceptance, recorded `Unresolved` outcomes, and expired leases each left a call unrecovered      |
|  [20]   | Kubernetes observation      | Live object, dry-run as render                      | Silent                               | Codex                                                                        | Dry-runs answer the object as it would be stored, never as it is                                                         |
|  [21]   | Size tables and action pins | `vendors` binary run by `bump`                      | Silent                               | Codex, its binary `bump`                                                     | Cargo builds every dependency of `xtask` whatever subcommand runs                                                        |
|  [22]   | Rust definition             | One entry point                                     | Row in the table                     | `cargo run --example backend`                                                | Probe: Cargo 1.100.1 refuses a script without `-Zscript`; an example reads development dependencies from a virtual root  |
|  [23]   | MCP                         | In `cli`                                            | Silent                               | Codex                                                                        | MCP revision 2026-07-28 answers each request alone, and `session` holds fixture connections                              |
|  [24]   | `--locked` through insta    | Forwarded                                           | Silent                               | Refused                                                                      | Probe: `cargo insta test -- --locked` reached nextest as a test-binary argument and failed                               |
|  [25]   | Musl links in the gate      | Built each run                                      | Silent                               | Refused                                                                      | Release builds link each platform, and the trial linked both targets; the gate's check holds type and target faults      |
|  [26]   | Options a form lacks        | Category-wide options                               | Silent                               | Refused                                                                      | BRIEF [08] row [03] moves a part where both forms hold its options                                                       |
|  [27]   | Deferred observations       | Conditional operations                              | Silent                               | Refused                                                                      | Endpoints not yet made hold nothing: its resources plan as `Create` over `Unknown` inputs under the re-render rule       |
|  [28]   | Root `pub use`, error enum  | Removed                                             | Silent                               | Refused                                                                      | Crates' own items at their root forward no crate                                                                         |
|  [29]   | Product words               | `Keep`, `Refusal`, part, member, Observation        | Silent                               | Refused here                                                                 | Consumers' words belong to BRIEF and SHAPE                                                                               |

Owner question: none remains. Every disagreement above was decided by a source read, a probe, or an owner ruling, and no choice left shapes the product beyond the owner decisions of section [10].

## [10]-[OWNER_DECISIONS]

| [INDEX] | [DATE]     | [DECISION]                                                                                                                                                               | [FOUNDATION] |
| :-----: | :--------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :----------: |
|  [01]   | 2026-11-29 | Every doc and code file is rebuilt now to the proper design; peers mined, never plugged; runtimes run as themselves; one form per choice; tests cut to real ones         |     All      |
|  [02]   | 2026-11-29 | Zirbana replaces OpenTofu, Pulumi, Alchemy, and Aspire; it runs none of their code and depends on no Terraform provider; vendor integration is its own core work in Rust |     [02]     |
|  [03]   | 2026-11-29 | Clients from the official Rust SDK, else a real generator over the vendor's spec, else a typed decode; lifecycle in the core graph; scope by the capability matrix       |     [02]     |
|  [04]   | 2026-11-29 | First release holds the whole scope                                                                                                                                      |     All      |
|  [05]   | 2026-11-29 | No test split into live and normal: every case sits in its crate's suite, and profiles select by need                                                                    |     [05]     |
