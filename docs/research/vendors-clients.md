# [VENDORS_CLIENTS]

Route (B) of the engine's vendor layer as of 2026-11-29: the engine owns one client per vendor, generated from that vendor's own API description, and plans each vendor resource itself. Facts come from shallow clones read at the commits section 09 names, specs downloaded from each vendor's published URL on 2026-11-29, generation trials of progenitor and openapi-generator on those specs, and dated pages. A fact with no source sits in section 08.

## [01]-[ALCHEMY_V2]

### [01.1]-[PIPELINE]

Alchemy v2 splits the work across repositories: `alchemy-run/distilled` generates one Effect SDK per vendor, and `alchemy-run/alchemy` writes resources over those SDKs:

| [INDEX] | [STAGE]  | [DOES]                                                                      | [WHERE]                                                                          |
| :-----: | :------- | :-------------------------------------------------------------------------- | :------------------------------------------------------------------------------- |
|  [01]   | Mirror   | Fetches each vendor's spec daily (cron `0 0 * * *`) and commits it          | 126 repositories of `distilled-mirror`, one per vendor                           |
|  [02]   | Convert  | Turns each spec format into a Smithy 2.0 JSON model, one per service        | `packages/<vendor>/scripts/convert.ts`, `packages/dev/src/codegen`               |
|  [03]   | Patch    | Applies RFC 6902 JSON Patch files to the vendor spec or to the Smithy model | `packages/<vendor>/patches/*.json`                                               |
|  [04]   | Generate | Compiles every patched Smithy model to TypeScript with one shared compiler  | `packages/dev/src/codegen/generator.ts`, `packages/<vendor>/scripts/generate.ts` |
|  [05]   | Runtime  | Protocols, typed errors, retries, pagination, credentials, telemetry        | `packages/core/src`                                                              |
|  [06]   | Resource | Hand-written lifecycle per resource over the generated SDK                  | `alchemy` `packages/<vendor>/src/<Service>/<Resource>.ts`                        |

Pipeline facts:
- Smithy 2.0 JSON is the one intermediate form: OpenAPI 2.0 and 3.x (`openapi.ts`, 2,458 lines), Google Discovery (`packages/gcp/scripts/convert.ts`), protobuf (`proto.ts`, 1,369 lines), and GraphQL all convert into it, and AWS reads the official `aws/api-models-aws` Smithy models unchanged
- Shared generation under `packages/dev/src/codegen` is 13,950 lines, and each vendor adds a pipeline file: Tailscale 114 lines, DigitalOcean 219, Hetzner 450, GCP 1,120, Azure 2,476, Cloudflare 3,376, AWS 4,556
- Vendor pipeline files state only what the spec cannot: DigitalOcean marks `[Public Preview]` tags unstable, accepts 202 as success because Droplet create answers 202 with the body, and maps per-operation servers to base URLs
- Patches fix what the live API does and the spec omits: Cloudflare holds 2,902 patch files, AWS 243, Azure 233, GCP 227, Kubernetes 88, DigitalOcean 42, Fly.io 33, Tailscale 11, Doppler 9, GitHub and Neon 7, Resend 6, Hetzner, Stripe, and Vercel 5
- Generated files under `src/services` are never edited: a wrong type, error, nullable field, or secret is a patch followed by `pnpm generate <vendor>`
- Every operation lists its typed errors: a patch adds an error shape with `smithy.api#error` and matchers on status, vendor code, or message, and Alchemy's rule forbids catching an untyped error by status

### [01.2]-[SPEC_SOURCES]

Distilled's fetch script per vendor names its source (`stacks/distilled-submodules/spec-repos/<vendor>/fetch-specs.ts`):
- DigitalOcean: the bundled OpenAPI 3.0 file its CI publishes at `api-engineering.nyc3.digitaloceanspaces.com/spec-ci/DigitalOcean-public.v2.yaml`, and Apache's OpenWhisk Swagger for Functions
- Cloudflare: every Markdown page of `developers.cloudflare.com/api/`, converted to Smithy by `spec-to-smithy.ts`, with `cloudflare/api-schemas` read only to fill gaps by hand in `manual-specs`
- Doppler: no first-party OpenAPI document exists; each reference page listed by `docs.doppler.com/llms.txt` inlines a per-path OpenAPI 3.1 snippet, and the script merges them
- Azure: the latest stable api-version per `Microsoft.*` provider from `Azure/azure-rest-api-specs`, fetched by a blobless sparse checkout closed over external `$ref`s, since a full checkout is tens of gigabytes
- GCP: every Discovery document from `discovery.googleapis.com/discovery/v1/apis`, beside `googleapis/googleapis`
- AWS: `aws/api-models-aws`, with `partitions.json` from `smithy-lang/smithy`
- Others: Tailscale, Hetzner, Neon, Vercel, Fly.io, Resend, Stripe, GitHub, and Kubernetes fetch the URLs section 06 lists

### [01.3]-[LIFECYCLE]

Every Alchemy resource is hand-written TypeScript. A provider implements `read`, `diff`, `reconcile`, `delete`, `list`, and optionally `lookup`, `observe`, `precreate`, `stables`, `tail`, and `logs` (`packages/alchemy/src/Provider.ts`):
- `reconcile` replaced the create and update pair and runs one observe, ensure, sync flow for a create, an update, and an adoption alike; branching its body on whether output exists is forbidden by `AGENTS.md`
- Observed cloud state is authoritative: earlier props are a hint to skip a no-op call, and tags diff against observed tags
- `AlreadyExists`, `NotFound`, and `ResourceInUse` errors are races to catch, and `delete` is idempotent
- Replacement rules, write-only fields, and drift checks are code in each file: Alchemy's `Droplet.ts` (774 lines) lists `region`, `size`, `image`, `userData`, `vpcUuid`, and `withDropletAgent` as replacing, `name`, `tags`, and backups as in-place, and disabling IPv6 as a replacement while enabling it is an action
- Ownership is a tag per resource (`alchemy:` and `alchemy:generation:`), so an interrupted deploy resumes on the droplet it created, and a same-named droplet without the tag needs `--adopt`

Resources are produced by an agent fleet Alchemy calls a software factory: agents catalog each distilled service, implement and live-test resources in waves, and turn every unmatched error into a distilled patch. Cloudflare went from 36 to 239 cataloged resources with more than 1,000 patched operations this way (`AGENTS.md`). Files declaring a resource type and their lines at commit `449ba5c`:

| [INDEX] | [VENDOR]     | [FILES] | [LINES] |
| :-----: | :----------- | ------: | ------: |
|  [01]   | AWS          |     724 | 562,784 |
|  [02]   | GCP          |     899 | 470,145 |
|  [03]   | Cloudflare   |     251 | 163,423 |
|  [04]   | Stripe       |      40 |  26,781 |
|  [05]   | DigitalOcean |      72 |  21,890 |
|  [06]   | Fly.io       |      18 |  20,725 |
|  [07]   | Hetzner      |      18 |  13,733 |
|  [08]   | Neon         |      20 |  12,573 |
|  [09]   | GitHub       |      17 |   9,772 |
|  [10]   | Kubernetes   |       5 |   6,575 |

AWS also holds one generic resource over Cloud Control (`packages/aws/src/CloudControl/Resource.ts`): it takes a CloudFormation type name and desired state, polls the request token until `SUCCESS`, and computes an RFC 6902 patch over the keys given.

### [01.4]-[RUNTIME]

Runtime concerns and where each one is handled:
- Retries: `packages/core/src/retry.ts` holds capped exponential backoff with full jitter, a separate base for throttling errors, `Retry-After` and `x-amz-retry-after` as minimums, and a token bucket per host; errors carry throttling and transient categories that select retries
- Pagination: `packages/core/src/pagination.ts` turns page, cursor, token, Relay, `Link` header, and single-page operations into a `Stream`, driven by `smithy.api#paginated` on the model; DigitalOcean's spec carries no pagination metadata, so patches stamp it
- Long-running operations: the SDK models none; GCP resources poll Google operations in resource code (498 files reference `waitForOperation`), and DigitalOcean resources poll actions
- Eventual consistency: resource code with bounded poll budgets, such as Droplet's 36 polls for create, 40 for actions, and 20 for a GET that lags a finished change by up to a minute; the speed rule caps retries at 8 to 10 and total backoff near 60 seconds

## [02]-[PULUMI_NATIVE]

Pulumi's providers generated from a vendor's own description, read at the commits section 09 names:

| [INDEX] | [PROVIDER]          | [SOURCE]                              | [LIFECYCLE_FROM]                                                              | [HAND_WRITTEN]                                     | [STATUS]               |
| :-----: | :------------------ | :------------------------------------ | :---------------------------------------------------------------------------- | :------------------------------------------------- | :--------------------- |
|  [01]   | `azure-native`      | `azure-rest-api-specs` submodule      | ARM conventions, `x-ms-mutability`, `readOnly`                                | 29 replace overrides, 7,253 lines custom resources | v3.32.0, 2026-11-19    |
|  [02]   | `aws-native`        | CloudFormation schema zips per region | `createOnlyProperties`, `readOnlyProperties`, `writeOnlyProperties`, handlers | 14,972 lines runtime                               | v1.86.0, 2026-11-18    |
|  [03]   | `google-native`     | 322 Discovery documents               | Method names and description prose                                            | 433 lines of overrides                             | Archived, unmaintained |
|  [04]   | `pulumi-kubernetes` | Cluster OpenAPI, server-side apply    | Hand table of replacing fields per kind                                       | 251-line table, 16,028 lines of await logic        | v4.35.0, 2026-11-24    |

Azure Native:
- Its codegen derives replacement from `x-ms-mutability`: a property without `update` forces a new resource, and a nested one does not replace the whole resource (`provider/pkg/gen/properties.go`)
- `provider/pkg/gen/replacement.go` (264 lines) holds `forceNewMap` and `noForceNewMap` where the spec is wrong, such as ElasticSan sizes declared create-only on the PUT body and updatable on the PATCH body
- `versions/v3-config.yaml` (785 hand-edited lines) picks one default api-version per resource across 273 modules
- Sub-resources definable inline or standalone (subnets of a virtual network) need special create, update, and read handling
- Pulumi's docs state the provider covers 100% of ARM resources and recommend it for every new Azure project

AWS Native:
- CloudFormation's registry schema states lifecycle as data: of 1,920 schemas in the copy read, 1,807 declare create, read, and delete handlers, 1,632 update, 1,737 list, 1,680 list create-only properties, and 531 write-only properties; `supported-types.txt` lists 1,962 types
- Cloud Control returns no result from a write, so the provider reads state back by `GetResource`, which omits write-only properties and leaves them undetectable as drift (issue #1373)
- Update patches are too coarse for nested fields: changing one nested field can patch its parent, dragging create-only siblings that Cloud Control rejects (epic #2944, opened 2026-04-24)
- Pulumi's AWS guide recommends the classic AWS provider first and Cloud Control resources only where a type is missing there

Google Native:
- Launched 2021-04-20 with 508 resource types; its README marked active development paused on 2023-11-10 (#933), the last release is v0.32.0 of 2023-11-29, and the repository was marked unmaintained on 2026-05-11 (#1247) and archived
- Pulumi published no cause; its notices point users to `pulumi-gcp`, which bridges Google's own Terraform provider
- Discovery documents state no lifecycle as data, so the generator inferred it: create from methods named `create`, `insert`, `submit`, or `register`, update from `patch`, `update`, `replaceService`, or `partialUpdateInstance`, delete from `delete` or `dropDatabase`, replacement from the text `Immutable.` in a description, and outputs from `Output only.` or `[Output Only]` (`provider/pkg/gen/discovery.go`, `schema.go`)
- Compute's Discovery document (revision 20261106) holds 3,392 such prose markers across 1,065 schemas

Kubernetes:
- Kubernetes OpenAPI states no immutability, so `provider/pkg/provider/diff.go` lists replacing fields per group, version, and kind by hand (StatefulSet selectors, PersistentVolume sources, Job templates)
- Readiness after apply is code per kind under `provider/pkg/await`

## [03]-[UNIFORM_APIS]

Uniform resource APIs remove per-resource lifecycle code where they state identity, mutability, and asynchronous completion for every type:

| [INDEX] | [VENDOR]   | [API]                                      | [STATES]                                                                                  | [COVERAGE]                                                                             |
| :-----: | :--------- | :----------------------------------------- | :---------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------- |
|  [01]   | AWS        | Cloud Control over CloudFormation registry | Primary identifier, create-only, read-only, write-only, handlers, tagging                 | 1,807 of 1,920 schemas with full handlers; 224 more read-only types                    |
|  [02]   | Azure      | Azure Resource Manager                     | PUT create-or-update on a resource ID, GET, PATCH, DELETE, LRO headers, `x-ms-mutability` | Every ARM resource provider                                                            |
|  [03]   | Google     | None; AIP standard methods per service     | `field_behavior`, `google.api.resource`, `operation_info` on protos                       | 7,435 protos with 3,163 `IMMUTABLE`, 21,695 `OUTPUT_ONLY`, 2,925 resources, 2,826 LROs |
|  [04]   | Kubernetes | Kubernetes API, server-side apply          | Group, version, kind; field managers; dry-run diffs                                       | Every built-in kind and CRD; immutability left to the server                           |
|  [05]   | Incus      | REST with background operations            | Operations under `/1.0/operations` for async work                                         | Instances, storage, networks, profiles, projects                                       |
|  [06]   | Others     | None                                       | Each vendor's own conventions                                                             | DigitalOcean, Cloudflare, Hetzner, Tailscale, Doppler, and the rest                    |

Cloud Control facts:
- Each operation runs alone and independently; a request can fail partly done, and a failure rolls nothing back (`docs.aws.amazon.com/cloudcontrolapi/latest/userguide/resource-operations.html`)
- One operation at a time runs per resource, and `client-token` makes create, update, and delete idempotent
- CloudFormation added 206 types across 88 services on 2026-11-24, built with an internal AI framework, and Cloud Control supports every new type and 224 read-only types across 99 services

Google facts:
- Google's own Declarative Client Library ended: Magic Modules PR #16759, merged 2026-03-27, converted the last 18 DCL resources to hand-written and dropped the dependency; DCL's 885 YAML files held 7,669 `x-kubernetes-immutable` marks
- Config Connector (v1.162.0, 2026-11-23) moves resources from its Terraform and DCL controllers to direct controllers over Google's Go SDKs: 169 folders under `pkg/controller/direct`, 377 generated files (6.1 MB) beside 1,630 hand-written files (11.6 MB)
- Google's Terraform provider states lifecycle in Magic Modules YAML: 1,195 files across 194 products, 3,332 `immutable: true`, 6,583 `output: true`, 613 `async` blocks, and 768 resources with `custom_code` drawing on 1,453 template files of 53,169 lines

Azure facts:
- 377 resource-manager folders hold TypeSpec sources (`tspconfig.yaml`), which compile to the Swagger 2.0 files under each `stable/<version>`
- Compute, Network, and Storage at their newest stable versions hold 458 `x-ms-long-running-operation`, 291 `x-ms-pageable`, 31 `x-ms-mutability`, 15 `x-ms-secret`, and 1,512 `readOnly` marks; mutability is sparse, which is why Azure Native keeps overrides

## [04]-[RUST_GENERATORS]

### [04.1]-[TOOLS]

Generators reachable from Rust at their newest releases:

| [INDEX] | [TOOL]                | [RELEASE]                                   | [INPUT]                       | [OUTPUT]                                     | [BUILD_NEEDS]           |
| :-----: | :-------------------- | :------------------------------------------ | :---------------------------- | :------------------------------------------- | :---------------------- |
|  [01]   | progenitor            | 0.17.0, 2026-11-19                          | OpenAPI 3.0.x alone           | reqwest client, macro, `build.rs`, or crate  | Rust                    |
|  [02]   | typify                | 0.10.2, 2026-11-25                          | JSON Schema, near Draft 7     | Rust types through the `typespace` crate     | Rust                    |
|  [03]   | openapi-generator     | v7.28.0, 2026-11-26                         | OpenAPI 2.0, 3.0, 3.1 in beta | `rust` (reqwest), `rust-server`, `rust-axum` | JVM                     |
|  [04]   | smithy-rs             | release-2026-11-24; `codegen-client` 0.1.41 | Smithy models                 | Whole client with waiters and paginators     | JDK 17, Gradle, Kotlin  |
|  [05]   | librarian (Google)    | Pinned in `librarian.yaml`                  | googleapis protos, Discovery  | 267 crates of `google-cloud-rust`            | Google's own tool       |
|  [06]   | typespec-rust (Azure) | No release, pushed 2026-11-24               | TypeSpec                      | Azure Rust crates                            | Node, TypeSpec compiler |
|  [07]   | k8s-openapi           | 0.29.0, 2026-10-28                          | Kubernetes OpenAPI            | Kubernetes types `kube` 5.2.0 uses           | Rust                    |
|  [08]   | Stainless             | Hosted, ended for new SDKs                  | OpenAPI and a config file     | Cloudflare's Go, TypeScript, Python SDKs     | Hosted service          |
|  [09]   | Speakeasy             | Hosted, generator AGPL-3.0                  | OpenAPI 3.0, 3.1              | Vercel's TypeScript SDK, Terraform providers | Hosted or Go binary     |

Tool facts:
- progenitor validates that the document version starts with `3.0.` and refuses others; it refuses cookie parameters, non-default path and query styles, request bodies with more than one media type, and content types beyond JSON, octet-stream, form, and text; paginated streams come only from `x-dropshot-pagination`
- typify's author states it handles roughly Draft 7, breaks on 2020-12 (the dialect of OpenAPI 3.1 and 3.2), and panics on references outside `$defs`; a re-architecture with a per-version IR and a normalizer is in progress (2026-05-10 post), and 0.10.0 moved rendering to `typespace`
- smithy-rs generates clients for `awsJson1_0`, `awsJson1_1`, `restJson1`, `restXml`, `awsQuery`, `ec2Query`, and `rpcv2Cbor`; any other wire form (Cloudflare's v4 envelope, a vendor error body) needs a protocol written as a Kotlin decorator, and its README declares every interface unstable
- OpenAPI to Smithy conversion outside distilled is `disneystreaming/smithy-translate` (v0.7.10, 2026-10-01), which emits `alloy` protocol traits smithy-rs does not read
- `google-cloud-rust` pins its inputs by commit and SHA-256 in `librarian.yaml` (googleapis, Discovery, protobuf, conformance), holds Compute's Discovery pin back with a stated reason, and supplies pagination streams and LRO pollers
- Azure's Rust SDK holds data-plane crates and one management crate, `azure_resourcemanager_keyvault`; the older `azure_mgmt_*` crates stopped (`azure_mgmt_compute` 0.21.0, 2024-10-16)
- Google's `google-apis-rs` (Discovery to Rust) is in maintenance mode, its `google-compute1` last published 2024-10-15
- Anthropic acquired Stainless on 2026-05-18, and Stainless stopped new signups, projects, and SDKs; Stainless lists Rust as experimental
- Speakeasy's generally available languages exclude Rust, and a Rust request stays open (speakeasy-api/speakeasy#1660)

### [04.2]-[TRIALS]

Each tool ran on the 13 OpenAPI and Swagger documents section 06 lists, unmodified, on 2026-11-29. progenitor 0.17.0, built from its repository at `182025b`, through `cargo progenitor`:

| [INDEX] | [SPEC]       | [VERSION] | [RESULT]                                                                      |
| :-----: | :----------- | :-------- | :---------------------------------------------------------------------------- |
|  [01]   | DigitalOcean | 3.0.0     | Refused: pattern `^[a-zA-Z0-9_\-\:]+$` fails as a Rust regex escape           |
|  [02]   | Cloudflare   | 3.0.3     | Panic in typify: no unique variant names for `<`, `>`, `<=`, `>=`, `==`, `!=` |
|  [03]   | GitHub       | 3.0.3     | Panic: `markdown/render-raw` request body has more than one media type        |
|  [04]   | Neon         | 3.0.3     | Refused: `multipart/form-data`                                                |
|  [05]   | Stripe       | 3.0.0     | Refused: `deepObject` query style                                             |
|  [06]   | Vercel       | 3.0.3     | Panic in typify: untyped enum of booleans and strings                         |
|  [07]   | Hetzner      | 3.1.2     | Refused at parse: 3.1 type arrays                                             |
|  [08]   | Tailscale    | 3.1.0     | Refused at parse: 3.1 type arrays                                             |
|  [09]   | Fly.io       | 3.1.0     | Refused at parse: 3.1 type arrays                                             |
|  [10]   | Resend       | 3.1.2     | Refused at parse: 3.1 type arrays                                             |
|  [11]   | Doppler      | 3.1.0     | Refused: version 3.1.0                                                        |
|  [12]   | Incus        | 2.0       | Refused at parse: Swagger 2.0 parameter form                                  |
|  [13]   | Kubernetes   | 2.0       | Refused at parse: Swagger 2.0 parameter form                                  |

openapi-generator v7.28.0, its `rust` target in the official container, then `cargo check` of each crate it wrote:

| [INDEX] | [SPEC]       | [FILES] | [CHECK]                                                                                                                                      |
| :-----: | :----------- | ------: | :------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Hetzner      |     311 | Compiles                                                                                                                                     |
|  [02]   | Doppler      |     264 | Compiles                                                                                                                                     |
|  [03]   | Neon         |     360 | Compiles                                                                                                                                     |
|  [04]   | Incus        |     466 | Compiles                                                                                                                                     |
|  [05]   | Tailscale    |     116 | 1 error: 3.1 `null` type emitted as a missing `models::Null`                                                                                 |
|  [06]   | Resend       |     365 | 1 error: same missing `models::Null`                                                                                                         |
|  [07]   | GitHub       |   2,299 | 2 errors: enum variant `String` defined twice                                                                                                |
|  [08]   | DigitalOcean |   1,987 | 3 errors: invalid variant name `ArrayVecstd::collections::HashMap`, `Default` enum clash                                                     |
|  [09]   | Vercel       |   2,871 | 8 errors: duplicate variant names, `Default` enum clash                                                                                      |
|  [10]   | Fly.io       |     209 | 20 errors: field `version` declared twice                                                                                                    |
|  [11]   | Kubernetes   |     878 | 21 errors: optional path parameters formatted with `Display`; crate version `unversioned` refused until edited                               |
|  [12]   | Cloudflare   |  10,461 | 77 errors: missing model types, duplicate names                                                                                              |
|  [13]   | Stripe       |   5,363 | 793 errors: unresolved paths, a missing module, duplicate `configuration` parameters; crate version `2026-11-18.endive` refused until edited |

Generated `rust` crates hold free functions over a `Configuration`, one error enum per operation keyed by HTTP status with an untyped fallback, caret dependency ranges, and no retries, pagination, or long-running operation handling.

### [04.3]-[ONE_PIPELINE]

No existing Rust tool covers every format Zirbana's vendors publish:
- AWS (Smithy), Google (protobuf and Discovery), and Kubernetes (Swagger 2.0) each have an official or established generated Rust crate set, each from its owner's own generator
- Azure (Swagger 2.0 and TypeSpec) has no generated Rust management crates beyond Key Vault
- OpenAPI vendors span 2.0, 3.0, and 3.1, and progenitor generated none of the 13 documents unmodified
- One pipeline over every format exists in distilled alone, by owning the converters and the compiler: every format into Smithy 2.0 JSON, one emitter out, patches in between

Fit with Zirbana's crates:
- `zirbana.schema.json` runs the other direction: schemars derives it from the Rust option types of `providers` and `catalog` for consumer builders, and vendor clients run spec to Rust
- Option types a consumer writes (`DigitaloceanServer { size, region }`) stay declared in `providers`, and each vendor file maps them to the generated client's request types in place of today's Terraform resources
- Generated vendor code follows the description's own rule: written by `cargo xtask write`, failed stale by `cargo xtask check`, committed, and marked `linguist-generated`
- typify reads JSON Schema into Rust, the inverse of schemars; CloudFormation schemas fit it, since 1,646 of 1,920 hold `definitions` and none `$defs`, the Draft 7 form typify reads

## [05]-[LIFECYCLE_GAP]

API descriptions state operations; declared resources also need their create, read, update, and delete operations, identity, replacing fields, computed fields, write-only fields, readiness, and import. Each system states that knowledge as follows:

| [INDEX] | [SYSTEM]                | [FORM]                                             | [PER_VENDOR_KNOWLEDGE]                                                          |
| :-----: | :---------------------- | :------------------------------------------------- | :------------------------------------------------------------------------------ |
|  [01]   | Alchemy                 | Hand-written TypeScript per resource               | All of it, 6,575 to 562,784 lines per vendor, plus spec patches                 |
|  [02]   | Azure Native            | ARM conventions, spec extensions, Go maps          | 29 override entries, 785 config lines, 7,253 custom lines over all of ARM       |
|  [03]   | AWS Native              | CloudFormation schema data                         | 14,972 runtime lines over 1,962 types, gaps in write-only and nested patches    |
|  [04]   | Google Native           | Name and prose heuristics, Go maps                 | 433 override lines, then abandoned                                              |
|  [05]   | pulumi-kubernetes       | Server-side apply, Go table, await code            | 251-line table, 16,028 await lines                                              |
|  [06]   | Magic Modules           | YAML per resource, custom code templates           | 1,195 YAML files, 53,169 template lines                                         |
|  [07]   | Config Connector        | Generated mappers, hand-written direct controllers | 1,630 hand files over 377 generated                                             |
|  [08]   | ACK (AWS on Kubernetes) | `generator.yaml` per service, hook templates       | S3 172 YAML lines, EC2 1,414 and 100 hooks, RDS 898 and 43 hooks                |
|  [09]   | Speakeasy Terraform     | OpenAPI extensions on operations and properties    | One annotation per operation and per replacing, computed, or read-only property |
|  [10]   | HashiCorp codegen       | `generator_config.yml` mapping paths to CRUD       | One entry per resource; tech preview, v0.3.0 of 2024-01-19                      |

Lifecycle vocabulary that exists as data:
- CloudFormation registry schema: `primaryIdentifier`, `createOnlyProperties`, `readOnlyProperties`, `writeOnlyProperties`, `handlers` with permissions and timeouts, `tagging`
- Google API annotations: `google.api.field_behavior` (`IMMUTABLE`, `OUTPUT_ONLY`, `INPUT_ONLY`, `REQUIRED`), `google.api.resource` patterns, `google.longrunning.operation_info`, and AIP standard methods (Get, List, Create, Update with a field mask, Delete)
- Azure Swagger extensions: `x-ms-mutability`, `readOnly`, `x-ms-secret`, `x-ms-long-running-operation`, `x-ms-pageable`, `x-ms-azure-resource`
- Kubernetes extensions: `x-kubernetes-group-version-kind`, `x-kubernetes-list-type`, `x-kubernetes-patch-strategy`, and CEL `x-kubernetes-validations` on CRDs
- Speakeasy extensions: `x-speakeasy-entity`, `x-speakeasy-entity-operation` (`Droplet#create`), `x-speakeasy-param-force-new`, `x-speakeasy-param-computed`, `x-speakeasy-param-readonly`
- OpenAPI Overlay 1.1.0 (2026-01-14) is the OpenAPI Initiative's standard for applying such additions to a vendor document kept separate from it

OpenAPI vendors state almost none of it: in the 13 documents, no property carries a create-only or replacement mark, `readOnly` appears 1,317 times in Cloudflare, 300 in DigitalOcean, 128 in GitHub, 38 in Incus, 6 in Tailscale, and 0 in the other eight, and no document states which operations form one resource. Behavior beyond static marks stays outside every vocabulary above: Droplet's actions endpoint, a GET lagging a change by a minute, IPv6 enable as an action against disable as a replacement, and a volume forcing delete before create.

## [06]-[VENDOR_COVERAGE]

Specs downloaded on 2026-11-29 from the URL named; operations count GET, PUT, POST, PATCH, and DELETE entries:

| [INDEX] | [VENDOR]     | [FORMAT]                           | [SOURCE]                                                                          | [OPS] | [RUST_SDK]                                                   |
| :-----: | :----------- | :--------------------------------- | :-------------------------------------------------------------------------------- | ----: | :----------------------------------------------------------- |
|  [01]   | DigitalOcean | OpenAPI 3.0.0                      | `api-engineering.nyc3.digitaloceanspaces.com/spec-ci/DigitalOcean-public.v2.yaml` |   935 | None official; Go `godo` hand-written                        |
|  [02]   | Cloudflare   | OpenAPI 3.0.3                      | `cloudflare/api-schemas` `openapi.json`                                           | 3,951 | `cloudflare-rs` 0.14.0, hand-written, 2025-03-13             |
|  [03]   | Backblaze B2 | OpenAPI 3.0.0 per page; S3         | `backblaze.com/apidocs/<operation>`, B2 Native API v4                             |     — | None official                                                |
|  [04]   | Doppler      | OpenAPI 3.1 snippets per page      | `docs.doppler.com/llms.txt` pages, merged by distilled                            |   141 | None official                                                |
|  [05]   | Tailscale    | OpenAPI 3.1.0                      | `api.tailscale.com/api/v2?outputOpenApiSchema=true`                               |    93 | None; Go client v1 archived 2025-10-08 for v2                |
|  [06]   | AWS          | Smithy 2.0; CloudFormation schemas | `aws/api-models-aws` (452 model files); `CloudformationSchema.zip` per region     |     — | `aws-sdk-*`, generated by smithy-rs                          |
|  [07]   | Azure        | Swagger 2.0, TypeSpec              | `Azure/azure-rest-api-specs`                                                      |     — | Data plane and Key Vault management, generated               |
|  [08]   | Google Cloud | Protobuf; Discovery                | `googleapis/googleapis` (7,435 protos); 528 Discovery documents                   |     — | `google-cloud-*`, 267 generated crates                       |
|  [09]   | Hetzner      | OpenAPI 3.1.2                      | `docs.hetzner.cloud/cloud.spec.json`                                              |   190 | None official; Go `hcloud-go` hand-written                   |
|  [10]   | Incus        | Swagger 2.0 from Go source         | `lxc/incus` `doc/rest-api.yaml`                                                   |   301 | None                                                         |
|  [11]   | Fly.io       | OpenAPI 3.1.0; GraphQL             | `docs.fly.io/api/machines/openapi.json`; `api.fly.io/graphql`                     |   104 | None; Go `fly-go`                                            |
|  [12]   | Vercel       | OpenAPI 3.0.3                      | `openapi.vercel.sh`                                                               |   489 | None; TypeScript SDK generated by Speakeasy                  |
|  [13]   | Neon         | OpenAPI 3.0.3                      | `neon.com/api_spec/release/v2.json`                                               |   195 | None                                                         |
|  [14]   | Stripe       | OpenAPI 3.0.0                      | `stripe/openapi` `latest/openapi.spec3.sdk.json`, v2602                           |   653 | None official; `async-stripe` 1.0.0-rc.10 generated          |
|  [15]   | Resend       | OpenAPI 3.1.2                      | `resend/resend-openapi` `resend.json`, info 1.5.1                                 |   144 | `resend-rs` 0.38.0, official, hand-written                   |
|  [16]   | GitHub       | OpenAPI 3.0.3; GraphQL             | `github/rest-api-description` `api.github.com.json`                               | 1,281 | None official; `octocrab` hand-written; Go and .NET by Kiota |
|  [17]   | Kubernetes   | Swagger 2.0                        | `kubernetes/kubernetes` `api/openapi-spec/swagger.json`                           | 1,163 | `kube` 5.2.0 over generated `k8s-openapi`                    |

Freshness:
- DigitalOcean publishes the bundle from its CI, and `digitalocean/openapi` was pushed 2026-11-27
- Cloudflare's `api-schemas` was pushed 2026-11-27; its documents carry Stainless and Fern extensions on every operation
- Hetzner's document changed on 2026-11-24, recorded by API Drifter as 380 breaking changes from rewritten 4xx and 5xx responses
- Tailscale's document changed on 2026-11-07 (API Drifter)
- Stripe tags a release per API version (v2602, 2026-11-18), GitHub's description was pushed 2026-11-26, and Resend's on 2026-11-27 with its last release v1.5.0 of 2026-02-23
- Distilled's mirrors of every vendor above were pushed 2026-11-27 to 2026-11-29 by their daily job
- Google's Compute Discovery revision is 20261106, and Google's own Rust SDK holds its Discovery pin back while a newer Compute API version waits for production

## [07]-[BUILD]

### [07.1]-[GENERATORS]

Vendor layers under route (B) take one generator per specification family, since no tool spans them:

| [INDEX] | [FAMILY]                 | [VENDORS]                                                                                                      | [CLIENT]                                                                                                 |
| :-----: | :----------------------- | :------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------- |
|  [01]   | Smithy                   | AWS                                                                                                            | Official `aws-sdk-*` crates, with `aws-sdk-cloudcontrol` for lifecycle                                   |
|  [02]   | Protobuf and Discovery   | Google Cloud                                                                                                   | Official `google-cloud-*` crates                                                                         |
|  [03]   | Kubernetes OpenAPI       | K3s, any cluster                                                                                               | `kube` and `k8s-openapi`, already in the engine                                                          |
|  [04]   | Swagger 2.0 and TypeSpec | Azure                                                                                                          | Zirbana's OpenAPI compiler over the stable Swagger files, which every provider has and TypeSpec does not |
|  [05]   | OpenAPI 2.0, 3.0, 3.1    | DigitalOcean, Cloudflare, B2, Doppler, Tailscale, Hetzner, Incus, Fly.io, Vercel, Neon, Stripe, Resend, GitHub | Zirbana's OpenAPI compiler                                                                               |

Zirbana's OpenAPI compiler is a crate of the engine, run by `cargo xtask write`:
- Parsing reads 2.0 and 3.x documents into one IR, with 3.1 schemas as JSON Schema 2020-12; `oas3` (0.22.0) parses 3.1 and `openapiv3` (2.2.0) parses 3.0
- Schema lowering is the compiler's own, since progenitor and typify generated none of the 13 documents and typify reads Draft 7 alone
- Emission writes Rust tokens through `quote` and `prettyplease`, one module per vendor, over `reqwest`
- Each operation lists its typed errors from the spec and its patches, as distilled's error matchers do
- openapi-generator is the nearest existing tool, and section 04.2 shows why it falls short: compile failures on 9 of 13 documents, errors keyed by status alone, no pagination, retries, or waits, and a JVM in the build
- Distilled is the proof of this shape: one IR, one emitter, and per-vendor pipeline files of 114 to 4,556 lines

### [07.2]-[SPECS]

Specs are inputs pinned like dependencies:
- One lock file lists each vendor's source URL or repository path, the commit or fetch date, and the SHA-256 of the bytes read, as `google-cloud-rust`'s `librarian.yaml` does for googleapis and Discovery
- Scheduled jobs fetch each source, commit the bytes when they change, and regeneration follows in review, as distilled's mirrors do daily
- Git sources (`aws/api-models-aws`, `Azure/azure-rest-api-specs`, `googleapis/googleapis`, `stripe/openapi`, `github/rest-api-description`, `resend/resend-openapi`, `lxc/incus`, `kubernetes/kubernetes`) pin a commit, and Azure takes a blobless sparse checkout of the newest stable version per provider closed over its `$ref`s
- URL sources (DigitalOcean, Tailscale, Hetzner, Neon, Vercel, Fly.io) pin the SHA-256 of the fetched bytes
- Doppler and Backblaze B2 publish per-page snippets alone, so their fetch assembles one document from the pages, as distilled's Doppler script does
- Corrections to a vendor document are RFC 6902 JSON Patch or Overlay 1.1 files beside its pin, applied before generation; `json-patch` 5.0.0 applies them

### [07.3]-[LIFECYCLE]

Lifecycle knowledge per vendor is data the generator reads, never code:
- AWS: CloudFormation registry schemas, pinned per region, give identity, replacing, computed, and write-only fields and handler timeouts for 1,807 types, and Cloud Control's `CreateResource`, `GetResource`, `UpdateResource` by JSON Patch, `DeleteResource`, and `GetResourceRequestStatus` carry them out
- Google Cloud: protos read by `protox` (0.10.0) give identity from `google.api.resource`, replacing fields from `IMMUTABLE`, computed fields from `OUTPUT_ONLY`, write-only fields from `INPUT_ONLY`, and waits from `operation_info`, over AIP standard methods
- Azure: ARM's uniform PUT, GET, PATCH, and DELETE on resource IDs, `x-ms-mutability`, `readOnly`, `x-ms-secret`, and `x-ms-long-running-operation`, with overrides where the spec is wrong, as Azure Native's 29 entries
- Kubernetes: server-side apply and dry-run give the diff, and a table of replacing fields per kind supplies what the API omits
- OpenAPI vendors: one Overlay 1.1 file per vendor maps operations to resources and marks replacing, computed, and write-only properties with Speakeasy's extensions, the one cross-vendor vocabulary in use (Vercel's document already carries `x-speakeasy-*`)

### [07.4]-[OWNED]

What Zirbana writes itself:
- OpenAPI compiler of section 07.1: parser IR, schema lowering, Rust emission, typed errors
- Readers of lifecycle data: CloudFormation schema, Google proto annotations, ARM extensions, Overlay files, all into one resource description the planner reads
- Runtime under generated clients: retries with jitter and `Retry-After`, pagination streams by style (page, cursor, token, `Link`), and waits on Cloud Control request tokens, ARM `Azure-AsyncOperation` and `Location` headers, Google operations, DigitalOcean actions, and Incus operations
- Per-vendor authentication: bearer tokens for most, SigV4 from `aws-sdk-*`, Google's auth crate, `azure_identity`, B2's account authorization step
- Generic reconcile flow in `planner` and `drivers`: observe, ensure, sync over the resource description, with ownership marks on each vendor object where the vendor holds tags or labels
- Record in `store` of each vendor resource a backend owns, in place of OpenTofu state, since no vendor API lists what a backend owns
- Patches and Overlay files per vendor, grown from live tests as Alchemy's factory grows distilled's

### [07.5]-[LIMITS]

Limits this route imposes:
- Lifecycle data covers static marks alone; asynchronous actions, convergence lag, action endpoints, and delete-before-create orderings have no standard field, and every system read states them as code (Alchemy's 774-line Droplet, Config Connector's 1,630 hand files, Magic Modules' 53,169 template lines)
- OpenAPI vendors state no replacing fields and no resource grouping, so each vendor's Overlay is written and kept by Zirbana from the vendor's documents and live tests
- Cloud Control leaves write-only properties invisible to drift, rolls back no partial failure, runs one operation per resource at a time, and lags CloudFormation's own type list
- Google offers no uniform resource API; Google's own generic layers (DCL, Discovery-generated Pulumi) ended, and Google's current paths keep hand-written lifecycle beside generated types
- Spec quality sets client quality: Cloudflare needed 2,902 patch files in distilled, and Doppler and B2 publish no whole document
- Zirbana's OpenAPI compiler is Zirbana's to maintain against OpenAPI 3.1 and 3.2, since progenitor and typify do not yet read 2020-12 schemas
- Each vendor added costs a spec pin, an Overlay, patches, and live tests; no Terraform provider's years of encoded behavior arrive with it
- Generated clients follow their spec's breaking changes (Hetzner's 380 on 2026-11-24), surfaced at regeneration as review diffs

## [08]-[UNRESOLVED]

- Why Pulumi stopped Google Native: no Pulumi statement names a cause beyond recommending `pulumi-gcp`; the prose heuristics of section 02 are evidence, not Pulumi's stated reason
- Why distilled reads Cloudflare's docs Markdown in place of `cloudflare/api-schemas`: no file in either repository states it
- Whether Backblaze publishes the B2 Native API as one OpenAPI document: per-page snippets alone were found
- Whether `tailscale-client-go-v2` is generated from Tailscale's OpenAPI document: its tree holds no generator file, and its README was not read
- Where Alchemy's Azure provider sits: its skill counts 1,193 Azure resources, and `packages` at `449ba5c` holds no Azure folder
- Whether Stainless serves existing customers' SDKs after its wind-down, and Cloudflare's plan for its SDKs: no Cloudflare statement was found
- Coverage of the ARM conventions across all providers: extension counts were read for Compute, Network, and Storage alone

## [09]-[SOURCES]

| [INDEX] | [SOURCE]                                                                                                                                                                                                                                                       | [DATE]                 |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :--------------------- |
|  [01]   | `alchemy-run/distilled` at `b62da67`: `packages/dev`, `packages/core`, `packages/*/scripts`, `stacks/distilled-submodules`                                                                                                                                     | 2026-11-29             |
|  [02]   | `alchemy-run/alchemy` at `449ba5c`: `AGENTS.md`, `packages/alchemy/src/Provider.ts`, `packages/*/src`, `.agents/skills/alchemy-provider`                                                                                                                       | 2026-11-28             |
|  [03]   | `distilled-mirror/spec-mirror-*` trees and `.github/workflows/update-specs.yml`, by `gh api`                                                                                                                                                                   | 2026-11-29             |
|  [04]   | `pulumi/pulumi-azure-native`: `provider/pkg/gen`, `provider/pkg/resources`, `versions`, `CLAUDE.md`                                                                                                                                                            | 2026-11-27             |
|  [05]   | `pulumi/pulumi-aws-native`: `aws-cloudformation-schema`, `provider/pkg`, `Makefile`, `ARCHITECTURE.md`                                                                                                                                                         | 2026-11-28             |
|  [06]   | `pulumi/pulumi-google-native` at `3000d16`: `provider/pkg/gen`, `README.md`                                                                                                                                                                                    | 2026-05-11             |
|  [07]   | https://github.com/pulumi/pulumi-google-native/pull/933 and /pull/1247                                                                                                                                                                                         | 2023-11-10, 2026-05-11 |
|  [08]   | https://www.pulumi.com/blog/pulumiup-google-native-provider/                                                                                                                                                                                                   | 2021-04-20             |
|  [09]   | `pulumi/pulumi-kubernetes`: `provider/pkg/provider/diff.go`, `provider/pkg/await`                                                                                                                                                                              | 2026-11-26             |
|  [10]   | https://github.com/pulumi/pulumi-aws-native/issues/1373, /issues/2944                                                                                                                                                                                          | 2024-02-26, 2026-04-24 |
|  [11]   | https://www.pulumi.com/docs/iac/guides/clouds/aws/providers/                                                                                                                                                                                                   | 2026-11-29             |
|  [12]   | https://www.pulumi.com/docs/iac/guides/clouds/azure/                                                                                                                                                                                                           | 2026-11-29             |
|  [13]   | https://docs.aws.amazon.com/cloudcontrolapi/latest/userguide/resource-operations.html                                                                                                                                                                          | 2026-11-29             |
|  [14]   | https://aws.amazon.com/about-aws/whats-new/2026/11/cloudformation-coverage-expansion/                                                                                                                                                                          | 2026-11-24             |
|  [15]   | https://github.com/aws/api-models-aws, tree by `gh api`                                                                                                                                                                                                        | 2026-11-29             |
|  [16]   | `GoogleCloudPlatform/declarative-resource-client-library`: `services/google/**/*.yaml`                                                                                                                                                                         | 2026-03-20             |
|  [17]   | https://github.com/GoogleCloudPlatform/magic-modules/pull/16759                                                                                                                                                                                                | 2026-03-27             |
|  [18]   | `GoogleCloudPlatform/magic-modules`: `mmv1/products`, `mmv1/templates/terraform`                                                                                                                                                                               | 2026-11-25             |
|  [19]   | `GoogleCloudPlatform/k8s-config-connector` `pkg/controller/direct`, by `gh api`; https://docs.cloud.google.com/config-connector/docs/concepts/controller-types                                                                                                 | 2026-11-30             |
|  [20]   | `googleapis/googleapis` at `fc38bc1`: `google/**/*.proto`                                                                                                                                                                                                      | 2026-11-26             |
|  [21]   | https://discovery.googleapis.com/discovery/v1/apis; Compute `$discovery/rest?version=v1`                                                                                                                                                                       | 2026-11-29             |
|  [22]   | `googleapis/google-cloud-rust`: `README.md`, `ARCHITECTURE.md`, `librarian.yaml`                                                                                                                                                                               | 2026-11-27             |
|  [23]   | `Azure/azure-rest-api-specs` at `7d33abc`: Compute, Network, Storage stable files; tree                                                                                                                                                                        | 2026-11-27             |
|  [24]   | `Azure/azure-sdk-for-rust` tree and README                                                                                                                                                                                                                     | 2026-11-27             |
|  [25]   | `aws-controllers-k8s/{s3,ec2,rds}-controller`: `generator.yaml`, `templates/hooks`                                                                                                                                                                             | 2026-11-29             |
|  [26]   | `crossplane/upjet` README                                                                                                                                                                                                                                      | 2026-11-24             |
|  [27]   | `oxidecomputer/progenitor` at `182025b`: `progenitor-impl/src`, `README.md`, `CHANGELOG.adoc`                                                                                                                                                                  | 2026-11-29             |
|  [28]   | `oxidecomputer/typify`: `CHANGELOG.adoc`                                                                                                                                                                                                                       | 2026-11-29             |
|  [29]   | https://ahl.dtrace.org/2026/05/10/typify2-wip/                                                                                                                                                                                                                 | 2026-05-10             |
|  [30]   | `smithy-lang/smithy-rs`: `README.md`, `codegen-core` protocols, `codegen-client` waiters                                                                                                                                                                       | 2026-11-29             |
|  [31]   | https://repo1.maven.org/maven2/software/amazon/smithy/rust/codegen-client/maven-metadata.xml                                                                                                                                                                   | 2026-11-23             |
|  [32]   | `disneystreaming/smithy-translate` `modules/docs/overview.md`                                                                                                                                                                                                  | 2026-10-05             |
|  [33]   | https://github.com/OpenAPITools/openapi-generator/releases/tag/v7.28.0                                                                                                                                                                                         | 2026-11-26             |
|  [34]   | https://www.anthropic.com/news/anthropic-acquires-stainless                                                                                                                                                                                                    | 2026-05-18             |
|  [35]   | https://scalar.com/resources/stainless-wind-down, quoting Stainless                                                                                                                                                                                            | 2026-09-30             |
|  [36]   | https://www.speakeasy.com/docs/speakeasy-reference/extensions; https://github.com/speakeasy-api/speakeasy/issues/1660                                                                                                                                          | 2026-11-29             |
|  [37]   | https://developer.hashicorp.com/terraform/plugin/code-generation/openapi-generator                                                                                                                                                                             | 2026-11-29             |
|  [38]   | https://spec.openapis.org/overlay/v1.1.0.html                                                                                                                                                                                                                  | 2026-01-14             |
|  [39]   | https://crates.io/api/v1/crates/{progenitor,typify,openapiv3,oas3,aws-sdk-ec2,aws-sdk-cloudcontrol,google-cloud-compute-v1,google-compute1,azure_core,azure_mgmt_compute,kube,k8s-openapi,octocrab,async-stripe,resend-rs,cloudflare,hcloud,protox,json-patch} | 2026-11-29             |
|  [40]   | Vendor specs at the URLs of section 06, downloaded                                                                                                                                                                                                             | 2026-11-29             |
|  [41]   | https://www.backblaze.com/apidocs/b2-upload-file                                                                                                                                                                                                               | 2026-11-29             |
|  [42]   | https://apidrifter.com/changes/hetzner-cloud/; https://apidrifter.com/changes/tailscale/                                                                                                                                                                       | 2026-11-24, 2026-11-07 |
|  [43]   | READMEs of `cloudflare/cloudflare-go`, `cloudflare/cloudflare-rs`, `vercel/sdk`, `resend/resend-rust`, `HenningHolmDE/hcloud-rust`, `arlyon/async-stripe`, `octokit/go-sdk`, `tailscale/tailscale-client-go`, `Byron/google-apis-rs`                           | 2026-11-29             |
|  [44]   | GitHub repository metadata and releases of every repository named, by `gh api graphql`                                                                                                                                                                         | 2026-11-29             |
