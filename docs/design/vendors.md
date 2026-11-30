# [VENDORS]

Vendor modules a definition imports, the vendor kinds each serves, each vendor's client and its generation, each kind's lifecycle as vendor data or typed Rust, recovery after an ambiguous create, and the conformance case that counts a kind as built.

## [01]-[TERMS]

Terms every subject uses in one meaning:

| [INDEX] | [TERM]                | [MEANING]                                                                       | [FIELD_WORD]                  |
| :-----: | :-------------------- | :------------------------------------------------------------------------------ | :---------------------------- |
|  [01]   | Vendor module         | `zirbana/<vendor>` of a declaring package, its builders the one way to name it  | Pulumi provider package       |
|  [02]   | Vendor kind           | Resource kind a vendor's API serves, a variant of the one closed set of kinds   | OpenTofu resource type        |
|  [03]   | Credential variable   | Variable a vendor's own client or CLI reads its credential from, one per vendor | `DIGITALOCEAN_ACCESS_TOKEN`   |
|  [04]   | Capability matrix row | Facts of one kind at one vendor that generation and lifecycle read              | Cloud Control resource schema |

## [02]-[MODULES]

Each vendor a definition names is one module, and its builders produce the values other kinds accept:

| [INDEX] | [MODULE]                  | [BUILDERS]                                       | [DECLARES]                                          |
| :-----: | :------------------------ | :----------------------------------------------- | :-------------------------------------------------- |
|  [01]   | `zirbana/digitalocean`    | `server`, `zone`                                 | Rented machine, DNS zone                            |
|  [02]   | `zirbana/aws`             | `server`, `s3`, `zone`                           | Machine, object storage and backup bucket, DNS zone |
|  [03]   | `zirbana/azure`           | `server`, `blob`, `redis`, `zone`                | Machine, object storage, kept key-value, DNS zone   |
|  [04]   | `zirbana/google`          | `server`, `model`, `storage`, `postgres`, `zone` | Machine, Gemini, storage, relational, DNS zone      |
|  [05]   | `zirbana/incus`           | `server`                                         | Instance of an Incus server                         |
|  [06]   | `zirbana/cloudflare`      | `zone`, `r2`, `tunnel`                           | DNS zone, object storage and backup bucket, Tunnel  |
|  [07]   | `zirbana/bunny`           | `cdn`                                            | CDN in front of self-hosted hosts                   |
|  [08]   | `zirbana/fastly`          | `cdn`                                            | CDN in front of self-hosted hosts                   |
|  [09]   | `zirbana/tailscale`       | `tailnet`                                        | Private network                                     |
|  [10]   | `zirbana/backblaze`       | `b2`                                             | Backup bucket                                       |
|  [11]   | `zirbana/neon`            | `postgres`                                       | Hosted relational form                              |
|  [12]   | `zirbana/aiven`           | `cache`                                          | Hosted cache form                                   |
|  [13]   | `zirbana/clickhousecloud` | `service`                                        | Hosted analytical form                              |
|  [14]   | `zirbana/doppler`         | `project`                                        | Hosted secret store                                 |
|  [15]   | `zirbana/github`          | `runner`                                         | Self-hosted runner daemon                           |
|  [16]   | `zirbana/grafana`         | `cloud`                                          | Hosted telemetry form                               |
|  [17]   | `zirbana/stripe`          | `events`                                         | Payment events                                      |
|  [18]   | `zirbana/resend`          | `mail`, `events`                                 | Delivering mail form, mail events                   |
|  [19]   | `zirbana/pagerduty`       | `service`                                        | On-call destination                                 |
|  [20]   | `zirbana/openai`          | `model`                                          | OpenAI's models                                     |
|  [21]   | `zirbana/anthropic`       | `model`                                          | Anthropic's models                                  |
|  [22]   | `zirbana/openrouter`      | `model`                                          | Open-weight and vendors' models                     |
|  [23]   | `zirbana`                 | `ssh`                                            | Owned machine, which is no vendor                   |

- Vendor modules are a vendor object in TypeScript, a module the root re-exports in Python, and a static class in C#
- Vendor values print as their module, a dot, and their builder (`"digitalocean.server"`), with their fields or as that text alone
- Each vendor owns its option types in its own module of `document`, a Rust name like `cloudflare::Zone` and a schema name like `CloudflareZone`
- Each module states its credential as one typed value, the variables its vendor's own client reads
- Vendors with kinds and no builder (Let's Encrypt, GitHub's repository and secrets, APNs, FCM) are reached through the values needing them
- Naming a vendor elsewhere in a definition chooses no form
- Vendor-only categories (payment events, push, vendor models, DNS zones) hold no member and no form choice, so each request names its vendor
- Their request is that vendor's builder (`stripe.events`, `anthropic.model`, `<vendor>.zone`), or the field naming it (`apple` and `google` of `push`)
- Requests whose vendor credential the environment lacks are refused at planning, naming the request and the credential variable
- ClickHouse Cloud's module is `clickhousecloud`, its brand words joined as `digitalocean` and `pagerduty` join theirs
- `clickhousecloud.service()` names one ClickHouse Cloud service per instance, its vendor's word, and `clickhouse` stays the request alone

Known names of a vendor:
- Fields taking a known name hold it as written, and their vendor refuses one at planning
- Each module's known names are data of its module, written by `cargo xtask bump` through its generated client, since resolving reads no network
- `bump` writes each compute vendor's sizes with memory, CPUs, GPUs, disk, and architecture, and its regions with their country
- `bump` writes each hosted vendor's regions the same way
- Sizes and regions outside the known names are read from the vendor's size and region lists at planning, as an owned machine's capacity is read
- So a size or region a vendor adds after a release places, prices, and holds its country with no release of this product

Accounts each module reaches:
- Cloudflare zones and buckets belong to the one account the token reaches, read through the client's account list at planning
- Tokens reaching more than one Cloudflare account are refused, listing each, since every Cloudflare call names an account and no writer names one
- Zone values hold their identity as `id`, `zone:<domain>`, which each `<vendor>.zone` takes by position and a route names, typed `ZoneId` in `document`
- Stated `backup` takes its bucket by position, `aws.s3('<bucket>')`, `backblaze.b2('<bucket>')`, or `cloudflare.r2('<bucket>')`, and `forms` refuses one
- Unstated `backup` names its bucket `<backend>-<environment>-backup`, and S3, Cloud Storage, and B2 names are global, so a taken one is refused by name at apply
- Buckets the engine makes for stored state or backup are private and take no field, and a share's bucket takes its request's fields
- Regions of a B2 bucket are the one its key's account fixes
- `doppler.project()` takes nothing: its project is named for the backend, the name Doppler's API reads it by
- Bootstrap reads that project, and where it is absent the first apply makes it by `projects-create`, as it makes the state bucket, with `DOPPLER_TOKEN` read from outside the store
- Each environment reads the config of its own name in that project, and Doppler's answer at planning is the one check of that name

## [03]-[CLIENTS]

Each vendor's client comes from the first source it publishes, the official Rust SDK, else its pinned specification generated, else a typed decode:

| [INDEX] | [VENDOR]         | [SOURCE]                                               | [CLIENT]                                              |
| :-----: | :--------------- | :----------------------------------------------------- | :---------------------------------------------------- |
|  [01]   | AWS              | Smithy                                                 | `aws-sdk-cloudcontrol`, else a service SDK            |
|  [02]   | Google Cloud     | Protobuf, Discovery for Compute Engine and Gemini      | `google-cloud-*`, `google-cloud-compute-v1`           |
|  [03]   | Azure            | Swagger 2.0 of ARM, bundled                            | Generated, tokens by `azure_identity`                 |
|  [04]   | DigitalOcean     | OpenAPI 3.0 `DigitalOcean-public.v2.yaml`              | Generated                                             |
|  [05]   | Incus            | Swagger 2.0 `doc/rest-api.yaml`                        | Generated                                             |
|  [06]   | Cloudflare       | OpenAPI 3.0 of `cloudflare/api-schemas`                | Generated, since the `cloudflare` crate is unfinished |
|  [07]   | Bunny            | OpenAPI 3.0 of its public API                          | Generated                                             |
|  [08]   | Fastly           | Fastly's own Rust SDK                                  | `fastly-api`                                          |
|  [09]   | Tailscale        | OpenAPI 3.1 its API answers                            | Generated                                             |
|  [10]   | Let's Encrypt    | RFC 8555 and RFC 9773                                  | `instant-acme`                                        |
|  [11]   | Neon             | OpenAPI 3.0 `api_spec/release/v2.json`                 | Generated                                             |
|  [12]   | Aiven            | OpenAPI 3.0 its API serves                             | Generated                                             |
|  [13]   | Backblaze        | B2 Native API pages, OpenAPI 3.0 per page              | Generated over the document assembled from them       |
|  [14]   | ClickHouse Cloud | OpenAPI 3.1 `api.clickhouse.cloud/v1`                  | Generated                                             |
|  [15]   | Doppler          | Reference pages, OpenAPI 3.1 per page                  | Generated over the document assembled from them       |
|  [16]   | GitHub           | OpenAPI 3.0 of `github/rest-api-description`           | Generated, `X-GitHub-Api-Version` its newest          |
|  [17]   | Grafana Cloud    | OpenAPI 3.0 of `grafana.com` and its `/apis` snapshots | Generated                                             |
|  [18]   | Stripe           | OpenAPI 3.0 of `stripe/openapi`                        | Generated, `Stripe-Version` its newest                |
|  [19]   | Resend           | Official Rust SDK                                      | `resend-rs`                                           |
|  [20]   | PagerDuty        | OpenAPI 3.0 of `PagerDuty/api-schema`                  | Generated                                             |
|  [21]   | OpenAI           | OpenAPI 3.1 of `openai/openai-openapi`                 | Generated                                             |
|  [22]   | OpenRouter       | OpenAPI 3.1 of its SDK's `in.openapi.yaml`             | Generated                                             |
|  [23]   | Anthropic, APNs  | No published description                               | Typed decode of each answer                           |
|  [24]   | FCM              | Discovery `fcm` v1                                     | Generated, keys by `google-cloud-iam-admin-v1`        |

- AWS kinds take Cloud Control where its handlers serve their operations, and the service SDK elsewhere, IAM's mutations among them
- Gemini's keys come from `google-cloud-apikeys-v2`, and its calls from a client generated over Discovery's `generativelanguage`
- Zones take `aws-sdk-route53`, `google-cloud-dns-v1`, a client generated over Azure DNS's `dns.json`, and DigitalOcean's and Cloudflare's generated clients
- Every S3-compatible store (R2, B2, SeaweedFS, RustFS, the state bucket) takes `aws-sdk-s3` with its own endpoint, and SeaweedFS's IAM `aws-sdk-iam`
- Generated clients hold no retries, pagination, or waits, which each kind's lifecycle supplies
- One client per vendor serves every boundary: provisioned kinds in the graph, the engine's bootstrap, and the relay's runtime calls

## [04]-[GENERATION]

`cargo xtask write` generates every client from the matrix and pinned inputs alone, and `cargo xtask check` regenerates and fails one that differs:
1. Pin: each vendor's specification source, a repository commit or a URL with the SHA-256 of the bytes read
2. Correct: RFC 6902 patch files beside the pin, applied by `json-patch`, each opening with `test` operations so a moved specification fails the patch by name
3. Select: Redocly CLI `bundle` with `filter-in` over the matrix's operation IDs of that vendor and `--remove-unused-components`
4. Bundle: the same `bundle` inlines ARM's cross-file `$ref`s into one reference-closed document
5. Generate: OpenAPI Generator's `rust` target, `library=reqwest`, `reqwestDefaultFeatures` dropping `native-tls`, under Zirbana's templates
6. Template: `api.mustache` returns status, headers, and the typed body or typed error, since ARM's `Azure-AsyncOperation` and Tailscale's `ETag` are headers the stock template drops
7. Write: one private package `zirbana-<vendor>-client` per vendor at `crates/clients/<vendor>`, its manifest rows `{ workspace = true }` by `Cargo.mustache`

- Clean checkouts regenerate every client without compiling one, since selection reads the matrix as data
- Assembled documents (Doppler, B2) join their pages into one document at step 1, each page pinned by its own SHA-256
- Selection keeps each vendor's client to the operations its kinds call, so Cloudflare and Stripe compile where their whole documents do not
- Breaking changes of a vendor appear at regeneration as a compile failure of the kinds they touch, named by the operation

## [05]-[LIFECYCLE]

Each kind's lifecycle states its create-only, computed, and write-only fields, its waits, and its retries, decoded from vendor metadata where the vendor publishes it:

| [INDEX] | [VENDOR]     | [METADATA]                                                                                 | [READ_BY]                    |
| :-----: | :----------- | :----------------------------------------------------------------------------------------- | :--------------------------- |
|  [01]   | AWS          | Registry schema: identifiers, create-, read-, and write-only fields, `handlers`, `tagging` | `serde` decode of the schema |
|  [02]   | Google Cloud | `google.api.field_behavior`, `google.api.resource`, `google.longrunning.operation_info`    | `protoc`, `prost-reflect`    |
|  [03]   | Azure        | `x-ms-mutability`, `readOnly`, `x-ms-secret`, `x-ms-long-running-operation`                | `serde` decode of the spec   |

- `xtask` writes each decoded table as typed Rust `vendors` reads, so no lifecycle fact is read at runtime
- Kinds take typed Rust where no metadata states their facts: every OpenAPI vendor, whose specifications hold no replacement rule, and the cases below
- DigitalOcean publishes no lifecycle metadata, so each kind's create-only fields, its actions, and its polling are typed Rust
- Compute Engine's protos hold no `field_behavior`, so its kinds' immutable fields, label fingerprints, and metadata fingerprints are typed Rust
- Azure states `computerName`, `adminUsername`, `customData`, and a disk's `creationData` create-only in prose alone, so typed Rust adds them beside its decoded table
- Cloud Control's handlers patch nested fields coarsely and leave write-only properties unread
- Diffs of those properties compare a fingerprint in the last-applied record
- Kubernetes kinds take no table and no row: field managers, dry-run, and `resourceVersion` and UID preconditions are the `kubernetes` crate's own

Typed Rust of a kind holds each of these where its vendor's behavior states it:
- Polling: a DigitalOcean action, an ARM `Azure-AsyncOperation`, a Compute Engine zone operation, an Incus background operation, a Neon project operation
- Convergence lag: a read that trails a finished change, retried until it answers the written value or its bound ends
- Action chains: a change applied as an action (IPv6 enabled on a Droplet) whose reverse is a replacement (IPv6 disabled)
- Delete-before-create orders: a name a vendor holds unique, freed before its new holder is made
- Retries honoring `Retry-After` on `429` and `503`, which hold the limiter of the quota scope that answered (account, token, or endpoint)
- Readiness: the vendor state a `Gate` waits on (`active`, `ACTIVE`, `Running`, `READY`)

No cross-vendor lifecycle language and no extension of another tool's generator enters, and every vendor kind's rules sit in its vendor's module of `vendors`.

## [06]-[MATRIX]

Capability matrix `crates/integrations/vendors/matrix.toml` scopes every vendor kind:
- Rows are vendor kinds the graph provisions, and the bootstrap inputs and runtime calls each vendor's client serves, each naming its boundary
- Rows are derived by walking the ten companies through every category and each member's forms
- `digitalocean.server` needs a Droplet, an SSH key, a firewall, a volume, and a reserved IP, and `aiven.cache()` an Aiven service
- Each row states kind, vendor, requests and companies reaching it, operation IDs, lifecycle source, identity, and ownership mark
- Each row states its idempotency key with scope and retention, recoverable identifiers, secret-return rule, recovery, and its case
- `xtask` decodes it with `serde` into typed rows for selection
- `vendors` decodes the same file, keying provisioned rows by `plan::ResourceKind` and refusing one naming no vendor kind or a vendor kind with no row
- Vendor-wide ratings form no row

## [07]-[RECOVERY]

Each kind's `Request` entry holds the key its vendor takes, and recovery of a `Request` with no `Applied` or `Failed` outcome, a recorded `Unresolved` among them, reads the evidence its row names:

| [INDEX] | [VENDOR]      | [IDEMPOTENCY]                                 | [RECOVERY]                                                      |
| :-----: | :------------ | :-------------------------------------------- | :-------------------------------------------------------------- |
|  [01]   | AWS           | `ClientToken`, 36 hours after use             | `GetResourceRequestStatus`, requests listed 7 days, then by tag |
|  [02]   | Azure         | `PUT` on a caller-named resource ID           | `GET` of that resource ID                                       |
|  [03]   | Google Cloud  | `requestId`, names unique in their location   | `get` by name                                                   |
|  [04]   | DigitalOcean  | None                                          | List by its address's tag, or a field its create stated         |
|  [05]   | Incus         | Name unique in its project, `409` on a repeat | `instance_get` by name, then its `user.*` keys                  |
|  [06]   | Cloudflare    | None                                          | List by name, `comment.exact`, or a rule's `ref`                |
|  [07]   | Tailscale     | `If-Match` on the policy's `ETag`             | `listTailnetKeys` by `description`, the policy by its `ETag`    |
|  [08]   | Let's Encrypt | Unexpired `pending` or `ready` order reused   | `onlyReturnExisting` account, its `Receipt`'s order URL         |
|  [09]   | Stripe        | `Idempotency-Key`, 30 days in v2              | Replay under its key, else a list matched on `metadata`         |
|  [10]   | Resend        | `Idempotency-Key`, 24 hours per endpoint      | Replay under its key, else a list by name                       |

- Marks name the whole address where the vendor holds room, so a backend's mark alone or a name no vendor keeps unique proves no ownership
- Recovery taking one object of its address records it by `Import`, and more than one match, or a match by a shared mark alone, stays `Unresolved`
- Kinds whose vendor takes no key and holds no mark are created in a form recovery finds
- DigitalOcean's reserved IP is created assigned for that reason, so its Droplet finds it
- Creation-only secrets (a Tailscale auth key, a Stripe signing secret, an R2 token's value) are sealed by the `Create` that returns them
- Lost creation-only secrets leave their operation `Unresolved`, and their object is found, deleted, and made again only through a plan a person approves
- Secrets a vendor answers on every read (a Tunnel's connector token, a Neon role's password) are read again and never replaced

## [08]-[CONFORMANCE]

Kinds count as built once their case passes against the vendor under the `account` profile, and an enum variant proves no coverage. Bootstrap and runtime rows take a case of their calls alone, and each provisioned kind's case runs every act its lifecycle holds:
1. `Create` from no state, its physical identity and ownership mark recorded
2. No operation on a second plan with nothing changed
3. Drift: a field changed by hand reads as `Drifted` at its path
4. Replacement: a create-only field changed plans a replacement and carries it out
5. `Import` of an object a person made, taken under its address
6. Interrupted create: the run killed after its `Request`, then recovered by its row's evidence with no second object
7. `Delete`, with nothing of its mark left at the vendor

Each lifecycle source takes one kind end to end beside its cases, with its client generated through matrix selection, `cargo deny check` passing, and both musl targets linking:

| [INDEX] | [SOURCE]                           | [KIND]                                                |
| :-----: | :--------------------------------- | :---------------------------------------------------- |
|  [01]   | Typed Rust over a generated client | DigitalOcean Droplet                                  |
|  [02]   | Typed Rust, Cloudflare             | R2 bucket with CORS and lock                          |
|  [03]   | Registry schema                    | Cloud Control `AWS::S3::Bucket`                       |
|  [04]   | `field_behavior`                   | Cloud Storage bucket                                  |
|  [05]   | ARM metadata                       | Virtual machine, polled by its `Azure-AsyncOperation` |

Stand-ins serve the acts a vendor's own account cannot run in every change:
- Incus system containers from `images:debian/13/cloud` with `openssh-server` added stand for a rented machine's boot: the engine's cloud-config, host key, root login, Docker, and firewall
- System containers share their guest's kernel, so a kernel `tailscaled` takes an Incus VM or a `tun` device handed to the container
- AWS Emulator serves the AWS kinds' create, read-back, drift, correction, and delete on `127.0.0.1` with no account
- Pebble stands for Let's Encrypt in every case of an order and its renewal
- No stand-in serves a plain-machine vendor's API or proves a vendor's metadata service or public address, so those acts run against the vendor alone
