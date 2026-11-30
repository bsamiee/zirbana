# [FOUNDATIONS]

Seven foundations of Zirbana's ground-up rebuild, proposed on 2026-11-29, attacked by one Codex and one Antigravity adversary, and decided by an Opus adjudicator on 2026-11-29. Each foundation states its decision, its form exactly, what current code it keeps, rewrites, or deletes, and each risk with the trial that proves it. Findings both adversaries made are applied; disagreements are decided in section [09] with the evidence that decided each. Crate facts were read from crate sources under `~/.cargo/registry/src` and crates.io metadata on 2026-11-29, and three probes ran (schemars 1.2.3 output, nextest 0.9.152 setup scripts, insta 1.49.0 `glob!`); a line marked inferred rests on reading, not on a run.

## [01]-[CORE_MODEL]

### [01.1]-[DECISION]

Every change the engine makes, to Docker, a supervisor, a machine, a share inside a part, a cluster, or a vendor, is an operation of one graph: resources with a logical address apart from their physical identity, observed records read each plan, a minimal stored record per resource, a pure diff into ordered operations with a cause each, a walk under a bound per endpoint, and a journal per unit whose manifest accepts each entry.

### [01.2]-[FORM]

Identities:

| [INDEX] | [NAME]                      | [IS]                                                                                                    | [SOURCE]                                   |
| :-----: | :-------------------------- | :------------------------------------------------------------------------------------------------------ | :----------------------------------------- |
|  [01]   | `Address`                   | `{ unit, kind, name }`, logical identity across plan, journal, print, and lock, apart from placement    | OpenTofu `internal/addrs`                  |
|  [02]   | `Kind`                      | Closed unit enum in `plan` of every object kind, vendor kinds included, each served by one system crate | Kubernetes `kind`                          |
|  [03]   | `PhysicalId`                | Native identity a system returned (container ID, Droplet ID, ARN, Kubernetes UID), recorded per address | Compose `ResourceID`, Pulumi `ID`          |
|  [04]   | `OperationId`               | Ordinal newtype of one executable operation inside its plan, `Copy` for `petgraph`'s `DiGraphMap`       | Compose `PlanNode` ID (`plan.go:123-168`)  |
|  [05]   | `Unit`, `Lineage`, `Serial` | Unit of state, its identity drawn once, and a count raised at each checkpoint                           | OpenTofu `internal/states`                 |
|  [06]   | `Endpoint`                  | Where an operation runs: this computer, a Lima guest, a machine, a cluster, a vendor account and region | DESIGN 17.1, replacing `Reach`, `On`, `At` |

Replacements keep both physical identities of one address until the old one retires, so a crash between create and delete leaves two recorded objects, never an unrecorded one.

Operations:
- `Operation { id, address, act, cause, after, scope }`: `after` lists the operations it waits on, `scope` the approved mutation scope (vendor account, project, parent, and native identity)
- `Act` is the one vocabulary of plan, print, and journal: `Read`, `Create`, `Update`, `Gate`, `Cutover`, `Copy`, `Verify`, `Fence`, `Delete`, `Import`, `Forget`
- `Cause` holds one variant per relation: `Absent`, `Changed { paths }`, `Immutable { paths }`, `Drifted { paths }`, `Moved { from }`, `Unwanted`, `Pending`, `InputReplaced`, `InputUnknown`, `Expired`
- Printing groups operations by address and names a create and a delete of one address a replacement, so no second vocabulary exists

Changes expand into ordered operations:

| [INDEX] | [CHANGE]                 | [OPERATIONS]                                                           |
| :-----: | :----------------------- | :--------------------------------------------------------------------- |
|  [01]   | New resource             | `Create`, `Gate`                                                       |
|  [02]   | Changed in place         | `Update`, `Gate`                                                       |
|  [03]   | Replace, stop first      | `Delete` of the old identity, `Create`, `Gate`                         |
|  [04]   | Replace, start first     | `Create`, `Gate`, `Cutover`, `Delete` of the old identity              |
|  [05]   | Move of stored data      | `Create` target, `Copy`, `Verify`, `Fence` source, `Cutover`, `Delete` |
|  [06]   | Existing object taken in | `Import`                                                               |

Start first holds where no host port or one-holder volume forbids a second copy, stop first elsewhere (Uncloud `strategy.go:452-475`).

Values and records:
- `Value<T>` is `Known(T)` or `Unknown { from: OperationId, path }` at field granularity, so a body with one unknown field still diffs its known fields at plan
- Secret fields hold `secrecy` types, and write-only paths come from each kind's lifecycle facts, so no value carries a sensitivity flag
- Live systems are read each plan: Docker objects, daemons, shares, cluster objects, and vendor resources
- Each address stores a minimal record: physical identities, ownership claim, a fingerprint of the last applied managed fields, its dependencies, and creation-only outputs sealed into the unit's credentials
- Diff is three-way, over wanted, observed, and last applied, so a field a person changed by hand reads as `Drifted` and a copied label proves no configuration equal (DESIGN 3435-3442)

Stages:
- `plan` resolves the document into the resolved backend: forms, defaults, placement, processes, and the order edges a kind needs (a volume before its container, a server's gate before its pooler, DESIGN 07.4)
- Each system crate renders its own objects from the resolved backend and reads its endpoint into observed records, judging what it read where the read enters (Docker's error text, `launchctl` output)
- Kubernetes observation is a server-side apply dry-run under Zirbana's field manager, so its diff stays pure like every other kind
- Diff is one pure function per kind, `(wanted, observed, last applied) -> (act, cause)`
- Deletion order comes from the dependencies recorded at the last apply joined with the wanted graph, so a removed resource still deletes after its dependents (OpenTofu `transform_destroy_edge.go:225-272`)
- Standalone `plan` mutates nothing, and an endpoint that exists only after an earlier operation (a machine not yet created) is a deferred observation, never an absence or a read failure

Plan basis and apply:
- Basis holds the document digest, the engine and description versions, each artifact digest, each read unit's `(lineage, serial)`, and each planned address's digest over the fields its diff read, never a whole endpoint
- Apply takes its locks, then checks the basis, then checks each native precondition (ETag, `resourceVersion`, UID, `If-Match`) immediately before the mutation it guards
- Operations whose inputs held `Unknown` render again from committed outcomes before their call; the new render fills values or drops work, and a render that adds a resource, a replacement, a destructive act, or a new order fails that operation as inconsistent and asks for a new plan (OpenTofu `node_resource_apply_instance.go:339-350,482-527`)

Walk:
- Graph is `petgraph::graphmap::DiGraphMap<OperationId, ()>`, its cycle check and topological order from `petgraph`, its ready set from in-degree
- Concurrency is a `tokio::sync::Semaphore` per endpoint: the processor count for a Docker endpoint (DESIGN 17.9), one guest operation at a time
- Vendor rates are a `governor` keyed rate limiter per vendor account at the vendor's stated rate, a fact apart from concurrency (Cloudflare limits per account, token, and endpoint)
- Failed operations block their dependents, and independent branches finish and report every failure together
- Removed containers free their name before a create takes it (DESIGN 17.9)

Journal per unit, in the state bucket or file:
- `manifest` is one versioned object holding lineage, serial, lock holder, journal head, and checkpoint, written under `If-Match` of its last version
- Entries are immutable objects `journal/<serial>/<seq>` written under `If-None-Match`, accepted when a manifest write advances the head past them
- `Request { operation, idempotency key, request fingerprint, valid until }` precedes each mutation, carrying the key the vendor takes (Cloud Control `ClientToken` valid 36 hours, Stripe `Idempotency-Key`)
- `Receipt { operation, receipt }` records an asynchronous operation's handle (Cloud Control `RequestToken`, ARM `Azure-AsyncOperation`, a DigitalOcean action) before polling
- `Outcome { operation, Applied { physical id, record } | Failed { error } | Unresolved }` closes each operation, and a timeout or lost answer is `Unresolved`, never `Failed`
- Checkpoint writes the snapshot, then a manifest raising the serial; entries below that serial are pruned after, and recovery reads entries of the manifest's serial alone
- Recovery of a `Request` with no `Outcome` plans a `Read` with cause `Pending`, then recovers by replay inside the key's validity, by polling its receipt, by the ownership mark, or by import of a recorded native identity; with no evidence left the operation stays `Unresolved` and the run stops naming it
- Replacement of an object whose creation-only output was lost happens only through a plan a person approves, never as automatic recovery

Locks and ownership:
- Locks are the manifest's holder claim with a lease, taken per mutated unit; units a plan only reads are pinned by `(lineage, serial)` in its basis, so environment and app applies run beside each other and the `account` unit locks only when it changes
- Holders start no operation once their lease cannot be renewed, and a new holder waits a full lease past the last renewal, since a state write fences no vendor call
- Logical ownership (the unit owning an address) is apart from physical mutation scope (vendor account, project, parent, native identity)
- Ownership marks go wherever the vendor holds tags, labels, a description, or a record comment (Alchemy's `alchemy:` tag, Docker labels); a plan meeting another backend's mark refuses the object by name, and `adopt` of it is an act
- Shared native documents (a tailnet policy file, a zone's settings) hold one owned fragment per backend, written through the vendor's conditional write (ETag), which keeps every other fragment (DESIGN 2769-2789)
- Untaggable objects need a durable ownership claim, an import of their native identity, or vendor-enforced uniqueness, read at `plan`; `check` reads one definition offline and judges no second backend

Placement:
- One requirements model: machines' allocatable memory, CPUs, GPUs, and disk; things' requests; place rows; previous placement records
- Capacity of a vendor machine comes from generated size tables of every compute vendor, written by `cargo xtask bump`, and of an owned machine from a `Read` its first apply runs before placing anything on it
- Machine placement filters feasible machines, then ranks by DESIGN 14.4's order (stay, fewest of that process, fewest things, first by name), Nomad's feasibility then ranking
- Each placement is recorded at the apply that makes it and read back, so a later machine or release moves nothing running
- Under `'cluster'` the requirements become pod requests, spread constraints, and node selectors, the engine records the node Kubernetes chose, and a stateful instance keeps its volume's node binding

Vendor resources in the same graph:
- Vendor kinds are `Kind` variants served by `vendors`, endpoint `Vendor { account, region }`, lifecycle of section 02
- Machines a vendor rents (a Droplet) and the containers placed on them form one graph: the machine's address is an input of its baseline operations, which are inputs of its containers, so one plan shows the chain

### [01.3]-[CODE]

| [INDEX] | [CODE]                                                                                                                                                      | [FATE]                                                               |
| :-----: | :---------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------- |
|  [01]   | `planner/src/{plan,share,machine,proxy,variables,error}.rs`, `docker.rs` `planned`, `parts`                                                                 | Rewrite as each system's render and diff                             |
|  [02]   | `planner/src/docker/{registry,deadline,probe}.rs`, `session.rs`, `tend.rs`, `supervisor.rs:390-398`, `supervisor/{launchd,systemd}.rs`, `docker.rs:654-680` | Keep, moved into their system crates                                 |
|  [03]   | `executor/src/lib.rs`                                                                                                                                       | Delete; the walk joins `deployment`, stage order becomes edges       |
|  [04]   | `store/src/bucket.rs`                                                                                                                                       | Rewrite: manifest, journal entries, checkpoints over `aws-sdk-s3`    |
|  [05]   | `store/src/file.rs`                                                                                                                                         | Keep as the file form of the same manifest                           |
|  [06]   | `store/src/exchange.rs`, `record.rs` port draws                                                                                                             | Delete; calls use `reqwest` at their owner, port draws join `docker` |
|  [07]   | `resolver/src/{placement,processes}.rs`, `lib.rs` two paths                                                                                                 | Rewrite as one path in `plan`, `local` an environment of one machine |
|  [08]   | `resolver/src/instances.rs` form order, `keep.rs`                                                                                                           | Keep, moved into `plan`                                              |
|  [09]   | `drivers/src/docker.rs` `changed`                                                                                                                           | Rewrite: recreate order leaves for the operation graph               |
|  [10]   | `cli/src/commands/plan.rs:119-120` state check writing the bucket                                                                                           | Rewrite: the capability check moves to bootstrap in `deployment`     |

### [01.4]-[RISKS]

| [INDEX] | [RISK]                                                            | [TRIAL]                                                                                                 |
| :-----: | :---------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------ |
|  [01]   | One graph bends for a kind (a share's steps, a guest's lifecycle) | Port `local`'s whole plan (guest, engine copy, timer, containers, daemons, shares) and print it         |
|  [02]   | Re-render at apply widens the approved work                       | Machine unknown at plan, a container naming it: the container renders again, a new replacement fails it |
|  [03]   | Recovery misreads an interrupted create                           | Kill a run between a vendor create and its `Outcome`, rerun: one object, found by key or mark           |
|  [04]   | Manifest and entries race under one unit                          | Two runs on one unit: the second refused at the holder claim, every entry accepted through the manifest |
|  [05]   | Lock takeover while the old holder still mutates                  | Stop a holder's renewals mid-apply: it starts nothing more, and the taker waits a full lease            |
|  [06]   | Placement moves a stateful part                                   | Add a machine to an environment holding PostgreSQL: nothing moves, a new replica lands by DESIGN 14.4   |
|  [07]   | Fresh machine planned before it exists                            | Plan, apply, plan again on a new machine: the first plan defers its reads, the second is all `NoOp`     |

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

Generation pipeline, run by `cargo xtask write` and repeated by `cargo xtask check`, which fails a generated file that differs:
1. Pins: each vendor's spec source (repository commit, or URL with the SHA-256 of the bytes read), as `google-cloud-rust`'s `librarian.yaml` pins googleapis
2. Corrections: RFC 6902 patch files beside the pin, applied by `json-patch`, each opening with `test` operations so a moved spec fails the patch by name
3. Selection: Redocly CLI `bundle` with the `filter-in` decorator over the matrix's operation IDs and `--remove-unused-components`, which also inlines ARM's cross-file `$ref`s into one reference-closed document
4. Generation: openapi-generator's `rust` target, `library=reqwest`, `reqwestDefaultFeatures` set to drop `native-tls`, under Zirbana's template directory
5. Templates: `api.mustache` returns status, headers, and the typed body or typed error, since the stock template drops headers ARM's operations need (`api.mustache:576-633`), and `Cargo.mustache` writes `{ workspace = true }` rows
6. Output: one private package per vendor at `crates/clients/<vendor>-client`, apart from hand code, since the generated modules name crate-root `apis` and `models` (`api.mustache:2-5`)

Generation reads the matrix and pinned inputs alone, so a clean checkout regenerates every client without compiling one.

Capability matrix, `crates/integrations/vendors/matrix.toml`:
- Rows are resource kinds, derived by walking BRIEF [04]'s ten companies through BRIEF [07]'s categories and DESIGN 06.1's members and forms (`digitalocean.server` needs a Droplet, an SSH key, a firewall, a volume, a reserved IP; `aiven.cache()` an Aiven service)
- Each row states: kind, vendor, requests and companies reaching it, operation IDs, lifecycle source, identity, ownership mark, idempotency scope and retention, recoverable identifiers, secret-return rule, recovery after an ambiguous create, and its acceptance case
- `xtask` decodes it with `serde` into typed rows for selection; `vendors` decodes the same file into rows keyed by `plan::Kind`, refusing a row naming no kind and a kind with no row
- Kinds count as built when their acceptance case passes under `acceptance-vendor`, and an enum variant proves no coverage
- Vendor-wide ratings form no row
- Matrix's first draft is a deliverable of this foundation, written before any vendor module

Lifecycle decoded from vendor metadata in `xtask`, written as typed tables `vendors` reads:

| [INDEX] | [VENDOR]     | [METADATA]                                                                                                                                                | [READ_BY]                                         |
| :-----: | :----------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------ |
|  [01]   | AWS          | Registry schema: `primaryIdentifier`, `createOnlyProperties`, `readOnlyProperties`, `writeOnlyProperties`, conditional create-only, `handlers`, `tagging` | `serde` decode of the meta-schema form            |
|  [02]   | Google Cloud | `google.api.field_behavior`, `google.api.resource`, `google.longrunning.operation_info` on AIP services                                                   | Official `protoc` descriptor set, `prost-reflect` |
|  [03]   | Azure        | `x-ms-mutability`, `readOnly`, `x-ms-secret`, `x-ms-long-running-operation` of the bundled spec                                                           | `serde` decode of the bundled document            |
|  [04]   | Kubernetes   | Field managers, dry-run, `resourceVersion`, UID preconditions; no forced ownership unless a plan states it                                                | `kube`                                            |

Lifecycle written as typed Rust per kind, where no metadata states it: OpenAPI vendors (whose specs hold no replacement rules), Compute Engine and other Discovery APIs, polling DigitalOcean actions, convergence lag (a read lagging a finished change), action chains (IPv6 enabled as an action, disabled as a replacement), delete-before-create orders, retries honoring `Retry-After`, and readiness. No cross-vendor lifecycle language and no Terraform-generation extension enters.

Boundaries, one client per vendor serving all three:

| [INDEX] | [BOUNDARY]       | [HOLDS]                                                                                        | [RUNS_IN]                          |
| :-----: | :--------------- | :--------------------------------------------------------------------------------------------- | :--------------------------------- |
|  [01]   | Provisioned      | Machines, DNS records, buckets, tunnels, tailnet keys, secret projects, branches, mail domains | Operation graph, journaled, locked |
|  [02]   | Engine bootstrap | State bucket before any state, account and token check, secret store read before a plan        | `deployment`, outside every unit   |
|  [03]   | Runtime delivery | Mail and push sent, vendor events verified, deduplicated, and replayed, webhooks delivered     | Relay (section [08])               |

Bootstrap holds no exemption: account and credential prerequisites are stated, the state bucket's creation takes a stable identity recovered by the vendor's documented operation, and its record enters state once state exists.

Ledger rows the vendors' own sources need, each a `deny.toml` row with its reason, listed from the resolved feature and target graphs of the musl trial:
- `time` enters through every direct dependent that names it (`aws-sigv4`, `aws-smithy-types`, `aws-config`, `google-cloud-auth`, `azure_identity`), and `jiff` stays the one time type of Zirbana's own code
- `reqwest` becomes the one HTTP client of Zirbana's own calls, since Google's, Resend's, and the generated clients use it; `hyper` stays beneath `bollard`'s Docker transport and `tonic`
- Duplicate versions the trial finds (`tower-http` 0.6 under `reqwest` and 0.7 under `kube-client`, `jiff` 0.2 under `kube-client` and `google-cloud-*`, `md5` under `google-cloud-storage`) take `skip` rows naming their source
- `miette` stays banned: `protoc` replaces `protox`, and `prost-reflect` runs with default features off

### [02.3]-[CODE]

| [INDEX] | [CODE]                                                                                    | [FATE]                                                               |
| :-----: | :---------------------------------------------------------------------------------------- | :------------------------------------------------------------------- |
|  [01]   | `providers/src/digitalocean.rs` sizes and regions by hand                                 | Rewrite: known names read through the generated client by `bump`     |
|  [02]   | `providers/src/lib.rs` central matches, Terraform credential names                        | Rewrite: vendor options in `document`, lifecycle in `vendors`        |
|  [03]   | `types/src/secret.rs` `Credential` as nested text arrays                                  | Rewrite: one typed variable name per credential, the vendor client's |
|  [04]   | `drivers/src/secrets.rs` Doppler by hand                                                  | Rewrite over the generated Doppler client                            |
|  [05]   | `store/src/bucket.rs:112-160` Cloudflare calls, `error.rs:43-52`                          | Move into bootstrap of `deployment` over the Cloudflare client       |
|  [06]   | `store/src/bucket.rs:162-219`, `drivers/src/share/seaweedfs.rs:154-209` hand S3 transport | Rewrite over `aws-sdk-s3` and `aws-sdk-iam`                          |
|  [07]   | `cloudflare.rs` `API`, `REGION`, `endpoint`                                               | Keep in `vendors`' Cloudflare module                                 |
|  [08]   | ARCHITECTURE 02.4, 03 row [01], PLAN 02.11 trials [01] to [03]                            | Delete every mention of `tofu`                                       |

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

| [INDEX] | [RISK]                                             | [TRIAL]                                                                                                                                    |
| :-----: | :------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Lifecycle source fails end to end                  | Droplet, R2 bucket with CORS and lock, Cloud Control `AWS::S3::Bucket`, GCS bucket: create, `NoOp`, drift, replace, import, delete, resume |
|  [02]   | Selection leaves an uncompilable client            | Cloudflare and Stripe through `filter-in` and pruning, compiled, against 77 and 793 errors of whole documents                              |
|  [03]   | ARM fails the pipeline                             | `ComputeRP.json` bundled, filtered, generated, and a VM created and polled through its async header                                        |
|  [04]   | Generation differs across computers                | `cargo xtask write` on an arm64 Mac and on Linux CI writes identical bytes                                                                 |
|  [05]   | Official SDKs break the ledger or the musl targets | `cargo deny check` and both musl links over `aws-sdk-cloudcontrol`, `aws-sdk-s3`, `google-cloud-storage`, `kube`, `resend-rs`              |
|  [06]   | `aws-sdk-s3` defaults break an S3-compatible store | State manifest, R2, SeaweedFS, and RustFS calls with `request_checksum_calculation` at `when_required`                                     |

## [03]-[INTERFACE_DESCRIPTION]

### [03.1]-[DECISION]

Every shape Zirbana owns keeps `serde` as its one codec and `schemars` as its one description derive, and `codegen` binds the `Schema` that `schemars` builds in process into one description by a typed decode of the wire grammar, with roles as typed values at their declaring fields and variants.

### [03.2]-[FORM]

- `schemars_derive` reads serde's own attributes through `serde_derive_internals` (`schemars_derive-1.2.3/src/ast/from_serde.rs`), so renames, tags, `deny_unknown_fields`, and defaults reach the schema as serde reads them, and no second derive parses them
- `xtask` builds `SchemaGenerator::default().root_schema_for::<Document>()` in process, and `codegen` decodes that `Schema` with `serde` into the description
- Binding reads the wire grammar alone: references, required fields, nullability, scalars, records with `additionalProperties: false`, maps, lists with `minItems`, word sets, tagged unions, `default`, and roles; a keyword outside that grammar fails the bind by name, and no Rust representation is inferred
- Defaults reach builders as the values `schemars` writes from `#[serde(default)]` and container defaults (probe: `"default": 7`, `"default": 0`, `"default": null`), which `schema.rs:203` drops today
- `Role` is one typed enum in `document`, attached by `#[schemars(transform = ...)]` at its declaring field or variant and written as `x-zirbana`: `Builder` on a variant, `Positional(n)` on each positional field, `Identity`, `Kind`, `Key`, `Attach`, `Uncalled`, `Fill`, `Forms`
- Tagged variants carry their `Builder` role, so the binding never reads a variant from a one-key object or a `const`
- Links name their target type by `JsonSchema::schema_name()`, and a field link sits on the field it marks, so no role holds a field name as text
- Builder modules come from `module_path!()` in the role expression, never from splitting a serde tag
- Binding checks the cross-shape rules alone: duplicate positions, a link with no target, and spellings two languages collide on
- One bind yields every language's spelling as overlay data (Pulumi's `language` overlays), and each writer reads that one description (Aspire's `AtsContext`); the bound description is an `insta` snapshot
- `zirbana.schema.json` at the root is that same `Schema` written for editors and review, read by no generator
- Decoding stays strict over `serde`: `tagged.rs`'s `Strict` and `Tagged`, `serde_with`'s `MapPreventDuplicates`, `nutype` checked values, and `serde_path_to_error` paths
- Decode reports the malformed value with its path and stops, and a decoded document then runs its independent checks, every refusal reported together through `validated` and `nonempty-collections` (DESIGN 02.4)
- Writers stay Zirbana's over `genco`, since no generator emits the builder form (positional, options, attach, keyed values)
- Canonical RFC 8785 bytes of requests and records come from `serde_jcs` over the same `serde` types

### [03.3]-[CODE]

| [INDEX] | [CODE]                                                         | [FATE]                                                                                |
| :-----: | :------------------------------------------------------------- | :------------------------------------------------------------------------------------ |
|  [01]   | `codegen/src/schema.rs`                                        | Rewrite as the typed decode of the wire grammar, reading `default`                    |
|  [02]   | `codegen/src/description/read.rs`, `description.rs`            | Rewrite: one bind over explicit roles, no inference from schema shapes                |
|  [03]   | `types/src/role.rs`                                            | Rewrite in `document`: positions as ordinals on fields, modules from `module_path!()` |
|  [04]   | `types/src/tagged.rs`                                          | Keep, moved into `document`                                                           |
|  [05]   | `nutype` text types (`Name`, `Domain`, `Key`, `Folder`)        | Keep                                                                                  |
|  [06]   | `codegen/src/{typescript,python}/builders.rs`                  | Rebuild: one language-neutral accept list, no exponential overloads                   |
|  [07]   | `typescript/src/test.ts` hand wire types, worker `messages.rs` | Generated from their `JsonSchema` shapes                                              |
|  [08]   | `zirbana.schema.json`                                          | Keep as the editors' file                                                             |

### [03.4]-[RISKS]

| [INDEX] | [RISK]                                                      | [TRIAL]                                                                                                    |
| :-----: | :---------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------- |
|  [01]   | Wire form of a shape lies outside the bound grammar         | Binding `Document` whole: each refusal names a keyword, each builder equals today's but for intended fixes |
|  [02]   | `default_field_values` defaults miss the schema             | Every defaulted field of `Document` carries its `default`, checked in the description snapshot             |
|  [03]   | Field-level roles land beside a `$ref` the binding misreads | Positional field typed by a `$defs` entry binds     its role and its target together                       |

## [04]-[LAYOUT]

### [04.1]-[DECISION]

Rust members sit at `crates/<category>/<crate>` with no `src/`, each concept whole in one crate on one side of a compiler-held boundary: `document`, `codegen`, and `plan` reach no I/O client, every system crate holds its render, diff, observation, and calls together, and `deployment` alone composes the systems, state, and bootstrap.

### [04.2]-[TREE]

```text
zirbana
├── crates
│   ├── interface
│   │   ├── document     # zirbana-document: names, measures, keep and lifetimes, refusals, secrets, slots, member and vendor options, decode, checks, roles
│   │   ├── codegen      # zirbana-codegen: description bind, builder and app file writers
│   │   ├── session      # zirbana-session: fixture session process, MCP, run-label reaping
│   │   └── cli          # zirbana-cli, binary zirbana: arguments, commands, exit codes
│   ├── reconciliation
│   │   ├── plan         # zirbana-plan: resolution, placement, Kind, Address, operations, causes, values, basis
│   │   ├── state        # zirbana-state: manifest, journal, checkpoints, locks, sealing, file and bucket forms
│   │   ├── shares       # zirbana-shares: share procedures inside PostgreSQL, Valkey, SeaweedFS, ClickHouse, Traefik
│   │   └── deployment   # zirbana-deployment: observation, plan assembly, walk, journal writes, recovery, bootstrap
│   ├── compute
│   │   ├── docker       # zirbana-docker: endpoints (socket, Lima guest, dial-stdio), objects, labels and hash, gate
│   │   ├── image        # zirbana-image: Git snapshot, build recipes to LLB, BuildKit solve, registry reads and pushes
│   │   └── kubernetes   # zirbana-kubernetes: K3s baseline, workloads by server-side apply
│   ├── hosts
│   │   ├── ssh          # zirbana-ssh: russh client, exec, staged writes, forwards
│   │   ├── machine      # zirbana-machine: baseline facts and converge, register of written files, pinned downloads, tailnet join
│   │   └── supervisor   # zirbana-supervisor: launchd property lists, systemd units, reads, acts, the tend timer
│   ├── integrations
│   │   ├── vendors      # zirbana-vendors: lifecycle per vendor kind, matrix.toml, generated lifecycle tables
│   │   └── relay        # zirbana-relay: runtime delivery program (section [08])
│   ├── clients
│   │   └── <vendor>-client  # zirbana-<vendor>-client: generated, private, one per OpenAPI vendor
│   └── background-work
│       ├── worker       # zirbana-worker: core, stores, decisions, migrations, installer, Rust API; published
│       └── worker-c     # zirbana-worker-c: C interface over worker
├── packages
│   ├── javascript       # zirbana, worker (Node-API binding crate inside)
│   ├── python           # zirbana, worker (PyO3 binding crate inside)
│   ├── dotnet           # Zirbana, Zirbana.Worker
│   └── rust             # zirbana: Rust declaring package and fixture client; published
├── tests                # support, acceptance, suites mirroring crates/ (section [05])
├── xtask                # write, check, bump
├── docs
├── zirbana.schema.json
├── Cargo.toml  Cargo.lock  rust-toolchain.toml  rustfmt.toml  clippy.toml
├── .cargo  .config
├── package.json  pnpm-workspace.yaml  pnpm-lock.yaml
└── pyproject.toml  uv.lock
```

Each crate holds `Cargo.toml` and `lib.rs` (`main.rs` for `cli`) beside its module files, `[lib] path = "lib.rs"`, `test = false`, `doctest = false`, `bench = false`, private modules under one root `pub use` list, and one error enum in its root.

### [04.3]-[NAMES]

| [INDEX] | [NAME]                                  | [SOURCE]                                                                                                 |
| :-----: | :-------------------------------------- | :------------------------------------------------------------------------------------------------------- |
|  [01]   | `interface`                             | SHAPE 01: the planes consumers meet, Declare (`document`, `codegen`), Act (`cli`), Test (`session`)      |
|  [02]   | `document`                              | DESIGN 02 `[DOCUMENT]`; absorbs `types`, `catalog`, and vendor options, as every consumer takes all four |
|  [03]   | `codegen`                               | Pulumi `pkg/codegen`, Dagger `cmd/codegen`; `generation` names a state generation in `plan` and NixOS    |
|  [04]   | `session`                               | DESIGN's fixture session                                                                                 |
|  [05]   | `cli`                                   | Typst, wasmtime, sqlx name the engine's package `-cli`; binary `zirbana`                                 |
|  [06]   | `reconciliation`                        | Desired state reconciled against observed (Compose `reconcile.go`, Kubernetes)                           |
|  [07]   | `plan`                                  | Terraform's and OpenTofu's word, whose plan phase evaluates configuration too                            |
|  [08]   | `state`                                 | OpenTofu `internal/states`, Pulumi state; replaces `store`, which collides with the Stores area          |
|  [09]   | `shares`                                | DESIGN's share procedure; `parts` names a broad word over one kind                                       |
|  [10]   | `deployment`                            | Pulumi `pkg/resource/deploy`, whose `Deployment` runs steps over a journaled snapshot                    |
|  [11]   | `compute`                               | BRIEF [07] area [01]                                                                                     |
|  [12]   | `docker`, `image`, `kubernetes`         | Each system's name; `image` is the OCI image specification's word                                        |
|  [13]   | `hosts`, `ssh`, `machine`, `supervisor` | Computers the engine reaches; the protocol's name; SHAPE's kind; launchd's and systemd's word            |
|  [14]   | `integrations`, `vendors`, `relay`      | BRIEF [07] area [10]; SHAPE's vendor modules; `integrations.md` 03.1                                     |
|  [15]   | `clients`                               | openapi-generator's output, an API client per vendor                                                     |
|  [16]   | `background-work`, `worker`             | BRIEF [07] area [07]; Temporal's and apalis's `worker`                                                   |

Binary name: private package `zirbana-cli` with `[[bin]] name = "zirbana"`, since the published Rust declaring package owns `zirbana` on crates.io and Cargo refuses two members of one name; the installed program has one name.

### [04.4]-[DIRECTIONS]

- `document` names no member; `codegen` and `plan` read `document`
- `state` reads `plan` and `document`
- System crates (`docker`, `image`, `kubernetes`, `machine`, `supervisor`, `shares`, `vendors`) read `plan` and `document`; `docker`, `kubernetes`, `machine`, and `supervisor` read `ssh`; `image` reads `docker`; `vendors` reads the `clients` packages
- `deployment` reads `plan`, `state`, every system crate, and `worker` for the work schema's installer
- `session` reads `deployment`; `cli` reads `session`, `deployment`, and `codegen`, and stays a thin entry
- `worker` reads no engine crate, and `worker-c` and the binding crates read `worker`
- `xtask` reads `document`, `codegen`, and `worker` with its `schemars` feature
- `cargo xtask check` fails when the resolved closure of `document`, `codegen`, or `plan` reaches `tokio`, `hyper`, `reqwest`, `bollard`, `russh`, `kube`, `sqlx`, `redis`, an `aws-*` or `google-cloud-*` crate, or a `clients` package, since `deny.toml` wrappers check direct edges alone (`deny.toml:17-20`, `bans.rs:570-575`)
- Manifests group rows by responsibility with dividers (`[PACKAGE]`, `[TARGETS]`, `[DEPENDENCIES]`, `[LINTS]`), and the root catalog by responsibility, never by vendor

Cycles of the proposal, and where each breaks:

| [INDEX] | [CYCLE]                                                                 | [BREAK]                                                                                                        |
| :-----: | :---------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------- |
|  [01]   | `plan`'s closed `Kind` held system bodies; systems read `plan`          | `Kind` is a unit enum; bodies stay in each system, and `deployment` holds the closed `Resource` enum over them |
|  [02]   | Walk in `plan` wrote `state`; `state` read `plan`                       | Walk and journal writes sit in `deployment`, above both                                                        |
|  [03]   | `state`'s bucket bootstrap called `vendors`; `vendors` read `plan`      | Bootstrap sits in `deployment`, and `state` opens a bucket it is handed                                        |
|  [04]   | `xtask` derived selection from `vendors`, which needs generated clients | Selection reads `matrix.toml` and pins alone                                                                   |

Leak of the proposal: `document` read `catalog` (`sqlx`, `redis` procedures) and `vendors` (SDK clients), and `codegen` and `xtask` read `document`, so every client linked into generation. Procedures moved to `shares`, clients to `clients` and `vendors`, and resolution into `plan`, which names no system.

### [04.5]-[MOVES]

| [INDEX] | [FROM]                                                                                                               | [TO]                                                     |
| :-----: | :------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------- |
|  [01]   | `types/src/{identity,keep,measure,refusal,secret,category,role,tagged}.rs`                                           | `document`, `identity.rs` split by concept               |
|  [02]   | `types/src/registry.rs`                                                                                              | `image`                                                  |
|  [03]   | `types/src/host.rs` (`Os`, `Scope`, `Supervisor`)                                                                    | `supervisor`, or `document` where a declaration names it |
|  [04]   | `document/src/*`, `catalog/src/*` options, pins, images, share plans, `providers/src/*` options                      | `document`                                               |
|  [05]   | `drivers/src/share/{postgres,valkey,seaweedfs,traefik}.rs`, `planner/src/share.rs`, `proxy.rs`                       | `shares`                                                 |
|  [06]   | `drivers/src/secrets.rs`, `providers/src/*` calls                                                                    | `vendors`                                                |
|  [07]   | `resolver/src/*`, `planner/src/plan.rs`                                                                              | `plan`, rewritten                                        |
|  [08]   | `executor/src/lib.rs`                                                                                                | `deployment`, rewritten                                  |
|  [09]   | `store/src/{bucket,file,record,error}.rs`                                                                            | `state`                                                  |
|  [10]   | `planner/src/docker{.rs,/}`, `drivers/src/docker{.rs,/access,context,guest,probe,sweep}.rs`, `planner/src/folder.rs` | `docker`                                                 |
|  [11]   | `drivers/src/{git,registry}.rs`, `drivers/src/docker/{solve,registry}.rs`, `catalog/src/bases/recipe.rs`             | `image`                                                  |
|  [12]   | `drivers/src/ssh.rs`                                                                                                 | `ssh`                                                    |
|  [13]   | `drivers/src/fetch.rs`                                                                                               | `machine`, over `reqwest`                                |
|  [14]   | `planner/src/machine.rs`, `drivers/src/machine.rs`                                                                   | `machine`                                                |
|  [15]   | `planner/src/supervisor{.rs,/}`, `drivers/src/supervisor{.rs,/}`, `planner/src/tend.rs`                              | `supervisor`                                             |
|  [16]   | `planner/src/{session,variables}.rs`, `cli/src/commands/session{.rs,/}`                                              | `session`                                                |
|  [17]   | `cli/src/commands/{plan,apply,up,unlock,tend,probe,exec}.rs` logic, `local.rs`                                       | `deployment`; `local.rs` dissolved                       |
|  [18]   | `cli/src/resources{.rs,/}`, `codegen/src/*`                                                                          | `codegen`                                                |
|  [19]   | `worker/*`                                                                                                           | `background-work/worker`                                 |
|  [20]   | `drivers/src/{lib,error}.rs`, `planner/src/{lib,error}.rs`, `types`, `catalog`, `providers`, `resolver`, `executor`  | Deleted                                                  |

### [04.6]-[RISKS]

| [INDEX] | [RISK]                                                   | [TRIAL]                                                                                           |
| :-----: | :------------------------------------------------------- | :------------------------------------------------------------------------------------------------ |
|  [01]   | Pure crate gains a client through a new edge             | `cargo xtask check` over a branch adding `tokio` to `plan` fails by name                          |
|  [02]   | `document` grows past one concept's folder form          | Concept folders under its root (`members/`, `vendors/`, `values/`) with each module private       |
|  [03]   | `deployment`'s closed `Resource` enum drifts from `Kind` | Each system's object constructor sets its address from its own body, and a mismatch is unstatable |

## [05]-[TESTS]

### [05.1]-[DECISION]

Suites sit under `tests/` mirroring `crates/`, one package per tested crate, each on the native test harness with `rstest`, `proptest`, `insta`, and `tokio::test`; cases against real systems sit in one `tests/acceptance` package outside the default filter, selected by explicit nextest profiles in which a missing prerequisite fails the run.

### [05.2]-[FORM]

- `tests/<category>/<crate>/` holds `Cargo.toml` (package `zirbana-<crate>-tests`, `[[test]] name = "<crate>" path = "main.rs"`), `main.rs`, case modules by subject, and `snapshots/`
- Suites exist only for crates holding real cases; no case is added for coverage, and a case stays where it fails for a fault a person could make and no other case fails for it
- `tests/support` is `zirbana-testing`, stable Rust and free of engine crates, so the worker suite builds on stable: one home per case, one run label every object carries, the engine binary through Cargo's artifact edge, one error type
- `tests/acceptance` is `zirbana-acceptance-tests`, one native target with modules by system (`docker`, `machine`, `supervisor`, `kubernetes`, `shares`, each vendor), outside `default-filter`
- Profiles `acceptance-host` (Docker, Lima, launchd, systemd guests, SSH) and `acceptance-vendor` (vendor accounts) select acceptance cases, and a vendor run narrows by a filter expression, never by which tokens are set
- Cases check their prerequisites at start, and a missing tool, guest, or credential fails the selected case
- Disposable services start once per acceptance run through nextest setup scripts (`[scripts.setup.*]`, `experimental = ["setup-scripts"]`, which nextest 0.9.152 requires), exporting their addresses through `NEXTEST_ENV`, since nextest runs each test in its own process
- Databases per case come from SQLx's test facilities, and installation cases run the worker's own installer
- Cleanup runs apart from the feature under test, and a serialization constraint goes only after its shared resource does
- Cross-language conformance: `tests/fixtures/definitions/<case>/` holds a definition per language beside one reviewed `document.json`, and the `codegen` suite runs `zirbana emit` over each case in all four languages through `insta::glob!`, which walks the folder at run time and reports every failing case
- Conformance needs node, uv, and the .NET SDK, which `mise install` sets, and a missing runtime fails the case
- Generated app files are snapshots, compiled by their language's compiler in the same suite
- Snapshots run under `cargo insta test --check --unreferenced reject` over the default packages, every snapshot case runs there, and acceptance cases assert state with no snapshot
- Worker suite runs targeted on stable twice, without and with `postgres`, under `CARGO_RESOLVER_FEATURE_UNIFICATION = "package"`, as `gate:clippy-stable` already sets
- Metrics counts, lexical I/O scans, and checker self-tests stay deleted; the closure rule of section [04.4] runs in `cargo xtask check`

### [05.3]-[CODE]

| [INDEX] | [CODE]                                                     | [FATE]                                                                              |
| :-----: | :--------------------------------------------------------- | :---------------------------------------------------------------------------------- |
|  [01]   | `tests/src/*`                                              | Kept bodies move by subject into their crate's suite, rows cut to one per partition |
|  [02]   | `live-tests/*`                                             | Kept bodies move into `tests/acceptance`, the package deleted                       |
|  [03]   | `crates/worker/tests/*`                                    | Move to `tests/background-work/worker`, one case list over both stores              |
|  [04]   | `xtask/tests/generated.rs`                                 | Keep                                                                                |
|  [05]   | `.config/nextest.toml` `here::` filter, `threads-required` | Rewrite to the two acceptance profiles and their setup scripts                      |
|  [06]   | `.config/mise.toml` `gate:nextest-stable`                  | Add `CARGO_RESOLVER_FEATURE_UNIFICATION = "package"` and the suite target           |

### [05.4]-[RISKS]

| [INDEX] | [RISK]                                                       | [TRIAL]                                                                                  |
| :-----: | :----------------------------------------------------------- | :--------------------------------------------------------------------------------------- |
|  [01]   | Setup script's service outlives a killed run                 | Kill an `acceptance-host` run mid-case: the run label reaps its containers               |
|  [02]   | `insta::glob!` hides one language's failure behind another's | Break one Python builder: the run names that case and language                           |
|  [03]   | Hosted CI lacks launchd and Lima                             | `acceptance-host` runs on the Mac gate, and CI runs the profile its runner holds by name |

## [06]-[WORKER_CORE]

### [06.1]-[DECISION]

Worker keeps PostgreSQL as its one durable store and its own PostgreSQL I/O, moves every decision into one sans-I/O machine its driver task runs, fences every mutation by a per-delivery token and an unexpired deadline, batches independent mutations through set-based SQL returning one outcome per row, owns its migrations, installer, and mover, and keeps `serde` messages whose description `codegen` generates for every language.

### [06.2]-[FORM]

- Decisions form one machine: events in (`Asked { slots }`, `Answered { call, result }`, `Tick { now }`, `Cancelled { delivery }`, `ShutdownAsked`), commands out (`Lease { count }`, `Renew { deliveries }`, `Complete { completions }`, `Fire { slot }`, `Wait { until }`), `now` always a value; `task.rs` is the driver that runs each command and feeds its answer back
- One lease identity type `{ job, delivery, attempt }` replaces the `(String, String)` and `(String, String, u64)` tuples, and a cancel names its delivery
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

| [INDEX] | [CODE]                                                               | [FATE]                                                                                                             |
| :-----: | :------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------- |
|  [01]   | `src/postgres.sql`                                                   | Keep relations; rebuild fences, batch calls, step journal, stream deliveries, transfer fingerprints, schedule keys |
|  [02]   | `src/decisions.rs`                                                   | Rebuild as the machine; delete `renewals` and the 400-year shift                                                   |
|  [03]   | `src/task.rs`                                                        | Rebuild as the driver; close-then-take on dropped polls, keep the clock                                            |
|  [04]   | `src/{messages,error,memory}.rs`                                     | Rebuild to DESIGN 11.3 and 11.8, the memory store with real leases                                                 |
|  [05]   | `src/postgres.rs` installer, `drivers/src/share/postgres.rs:335-347` | One installer over SQLx's migrator; the engine's copy and `catalog/src/postgres.rs:87,89` source includes deleted  |
|  [06]   | `src/lib.rs` re-exports of `croner` and `jiff`                       | Delete                                                                                                             |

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

`tsc --showConfig` of the project's own TypeScript compiler, run at the TypeScript host boundary and decoded by `serde_json`, replaces `codegen/src/typescript/tsconfig.rs`'s `extends`, specifier, and `exports` resolution and `cli/src/resources.rs:29-54`; Zirbana's file-placement rule reads its answer, and the TypeScript declaring package names `typescript` as its peer dependency.

### [07.3]-[LEAVE]

| [INDEX] | [TOOL]                                                   | [WHY]                                                           |
| :-----: | :------------------------------------------------------- | :-------------------------------------------------------------- |
|  [01]   | `rusty-s3`, `instant-xml`, `md-5`                        | `aws-sdk-s3` and `aws-sdk-iam` sign, parse, and check each call |
|  [02]   | `jsonc-parser`                                           | `tsc --showConfig` prints JSON, and no other JSONC read remains |
|  [03]   | `hyper-rustls` in Zirbana's own manifests                | `reqwest` serves every fetch                                    |
|  [04]   | `tonic-prost-build` for Zirbana's own protocols          | No protocol of Zirbana's own enters                             |
|  [05]   | OpenTofu, `tofu` fetch rows, Terraform JSON writer plans | Owner decision                                                  |

Refused, never entering: `facet` and its crates, a `zirbana-describe` derive, `typify`, `protox`, `oxc_resolver`, `libtest-mimic`, `reqwest-middleware`, and Speakeasy extensions as lifecycle data (section [09]).

### [07.4]-[WORKSPACE]

- `.cargo/config.toml` drops `fine-grain-locking = true`, as cargo#17508 deadlocked concurrent builds
- `[profile.dist]` adds `overflow-checks = true`
- `rust-toolchain.toml` adds `rust-docs-json` and `llvm-tools`
- Library manifests add `bench = false`
- `deny.toml` gains the `time` wrappers and `skip` rows of section [02.2], keeps `miette` and `simd-json` banned, and drops the `reqwest` ban

### [07.5]-[RISKS]

| [INDEX] | [RISK]                                                | [TRIAL]                                                                                           |
| :-----: | :---------------------------------------------------- | :------------------------------------------------------------------------------------------------ |
|  [01]   | `tsc --showConfig` lacks a fact placement needs       | Today's `tsconfig.rs` cases, project references, and no-input configurations through the compiler |
|  [02]   | JVM, Redocly, and `protoc` break the gate's one setup | `mise run gate` on a fresh clone of this Mac and of CI                                            |
|  [03]   | `plist` decodes a launchd value unlike launchd        | Every property list Zirbana writes, loaded by `launchctl bootstrap` and read back                 |

## [08]-[GAPS]

First-release scope holds areas no foundation above decides, each owed its own foundation, attacked by the same adversary pair, before its crates exist:
- Relay and integrations runtime: inbound verification per vendor protocol, Standard Webhooks for outbound, deduplication, replay, mail, push, payment events, model gateway
- Observation and hardening: collector, dashboards, rules, objectives, probes, error tracking, firewall, rate limits, intrusion bans, image scanning
- Data movement: backups, restores, point-in-time recovery, major upgrades, moves between forms, replication, change capture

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
|  [19]   | Real-system cases in one package outside the default filter, explicit profiles                                      |     [05]     |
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
|  [19]   | TypeScript configuration     | `tsc --showConfig`                              | `jsonc-parser` and hand resolution                 | Codex                                                          | Compiler states resolved configuration; hand `extends` and `exports` resolution is what it states                                                 |
|  [20]   | Acceptance package           | `tests/acceptance`, native target               | `tests/live`, `libtest-mimic`                      | Codex                                                          | Profiles and failing prerequisites leave no listing-time decision; Terraform names real-system tests acceptance tests                             |
|  [21]   | Cross-language fixtures      | All four languages required                     | `libtest-mimic` over the corpus                    | `insta::glob!`, all four required                              | `insta-1.49.0/src/glob.rs` walks at run time and counts failures; `rstest` `#[files]` misses new files (STANDARD 03)                              |
|  [22]   | Profile names                | Host and cloud, unnamed                         | `live-local`, `live-cloud`                         | `acceptance-host`, `acceptance-vendor`                         | Package's field term with each one-of-two qualifier; vendors reach beyond clouds (Stripe, Resend)                                                 |
|  [23]   | Missing prerequisite         | Fails the selected run                          | Fails, but vendor tokens filter cases              | Codex                                                          | Filtering by token presence is Aspire's silent skip (`test-architecture.md` 191)                                                                  |
|  [24]   | Shared database server       | Outside test processes                          | Per binary                                         | Nextest setup script                                           | Probe: nextest 0.9.152 setup script exported a value to a test through `NEXTEST_ENV`                                                              |
|  [25]   | Worker migrations            | SQLx migrator                                   | Hand scripts, minimum version                      | SQLx migrator, minimum version kept                            | `migrator.rs:158-183` holds order, checksums, advisory lock; rolling deploys need the version range                                               |
|  [26]   | Worker message description   | `xtask` supplies metadata                       | `Describe` behind a feature                        | `JsonSchema` behind the `schemars` feature                     | Decision [01]; Cargo names an optional dependency's feature by the dependency                                                                     |
|  [27]   | Live records stored          | Last-applied fields stored                      | Silent                                             | Codex                                                          | DESIGN 3435-3442: a copied label proves no equal configuration                                                                                    |
|  [28]   | Kubernetes placement         | Kubernetes schedules, engine observes           | Same requirements, capacity tables                 | Both                                                           | Spread constraints bound feasibility and fix no node                                                                                              |

Owner question: none remains. Every disagreement above was decided by a source read or a probe, and no choice left shapes the product beyond the owner decisions of section [11].

## [10]-[BRIEF_EDITS]

Edits both adversaries support:

| [INDEX] | [PLACE]                | [FROM]                                                                                                | [TO]                                                                                                                                                                                       |
| :-----: | :--------------------- | :---------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | [01], line 33          | "Logic exists once, in the engine, each declaring package is a typed interface to it in one language" | "Logic exists once: in the engine, in the programs it deploys (the relay), and in the worker library, and each declaring package and binding is a typed interface to them in one language" |
|  [02]   | [01], line 35          | "No project commits generated output, and reading needs no piece of Zirbana in production."           | "Reading an app file needs no piece of Zirbana in production, and an app with background work takes the worker library as its production dependency."                                      |
|  [03]   | [07] Stores row        | "Relational, embedded, cache, kept key-value, queue, stream, object, analytical, vector"              | "Relational, embedded, cache, kept key-value, queue, stream, object, analytical, vector, time series, search and its indexing"                                                             |
|  [04]   | [07] Networking row    | "..., service addresses, private network"                                                             | "..., service addresses, private network, fixed egress addresses, API gateway, device ingress over MQTT"                                                                                   |
|  [05]   | [07] Identity row      | "User identity provider, authorization, secrets, operator access"                                     | "User identity provider, authorization, secrets and their rotation, operator access, machine and device identity, audit logs"                                                              |
|  [06]   | [07] Delivery row      | "..., drift, cost"                                                                                    | "..., drift, cost, feature flags"                                                                                                                                                          |
|  [07]   | [07] Data movement row | "..., major upgrades, moves of stored data"                                                           | "..., major upgrades, moves of stored data, replication, change capture, data migrations, exports"                                                                                         |
|  [08]   | [07] Integrations row  | "..., payment events, models, notifications, ..."                                                     | "..., payment events, model and inference gateways, notifications, ..."                                                                                                                    |
|  [09]   | [07] Inside list       | "Regions, and machines with GPUs"                                                                     | "Regions with routing and data residency, and machines with GPUs"                                                                                                                          |

Edits decided here:

| [INDEX] | [PLACE]              | [FROM]                                                                                                 | [TO]                                                                                                                                                | [EVIDENCE]                                                                  |
| :-----: | :------------------- | :----------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------- |
|  [01]   | [01], after line 35  | None                                                                                                   | "No project commits generated output but the CI workflow GitHub reads from the repository, which the engine writes and `check` refuses when stale." | GitHub reads workflows from `.github/workflows` alone                       |
|  [02]   | [01] row [02]        | "`zirbana`, development dependency with fixtures, CLI"                                                 | "`zirbana`, development dependency with fixtures and the CLI, the Rust crate fetching its pinned engine release at first use"                       | crates.io holds no binary, Cargo puts no dependency's binary on `PATH`      |
|  [03]   | [06.5] row [05]      | "Ownership per record, held in Zirbana's store"                                                        | "Ownership per record in Zirbana's store, and a mark in the record's comment or tag where the vendor holds one, never a TXT entry"                  | Foundation [01] ownership marks                                             |
|  [04]   | [06.7] row [01]      | "One verifier and one signer for every vendor"                                                         | "One signer of every webhook Zirbana sends, each vendor's own scheme verified on receipt"                                                           | Stripe's `Stripe-Signature` is no Standard Webhooks header                  |
|  [05]   | [08] row [02]        | "One file in its folder, one line at root"                                                             | "One value in the definition, in whichever module of its language the project keeps it"                                                             | [04]'s rule refuses a second file                                           |
|  [06]   | [09], line 305       | "Zirbana converts stored files of a part across a major release itself, with no person running a step" | "Zirbana converts stored files of a part across every release that changes their format, prereleases included, with no person running a step"       | PostgreSQL beta notes direct `pg_upgrade` or a dump between betas           |
|  [07]   | [10], after line 316 | None                                                                                                   | "A form is supported once a move from every other form of its category keeps the consumer's interface, identities, and data"                        | Zitadel passkeys and client identities hold no move (`integrations.md` 467) |
|  [08]   | [10], line 323       | "Docker Engine, BuildKit, PostgreSQL, systemd, launchd, and each vendor's API"                         | "Docker Engine, BuildKit, Lima, K3s, PostgreSQL, systemd, launchd, and each vendor's API"                                                           | [06]'s list names Lima and K3s                                              |

Refused: Antigravity's newest-stable rule for stateful images (edit [15] keeps the owner's prerelease rule by converting across format changes), and its phasing of the first-release scope (owner decision [11] row [04]; section [08] owes the missing foundations).

## [11]-[OWNER_DECISIONS]

| [INDEX] | [DATE]     | [DECISION]                                                                                                                                                               | [FOUNDATION] |
| :-----: | :--------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :----------: |
|  [01]   | 2026-11-29 | Every doc and code file is rebuilt now to the proper design; peers mined, never plugged; runtimes run as themselves; one form per choice; tests cut to real ones         |     All      |
|  [02]   | 2026-11-29 | Zirbana replaces OpenTofu, Pulumi, Alchemy, and Aspire; it runs none of their code and depends on no Terraform provider; vendor integration is its own core work in Rust |     [02]     |
|  [03]   | 2026-11-29 | Clients from the official Rust SDK, else a real generator over the vendor's spec, else a typed decode; lifecycle in the core graph; scope by the capability matrix       |     [02]     |
|  [04]   | 2026-11-29 | First release holds the whole scope                                                                                                                                      |     All      |
