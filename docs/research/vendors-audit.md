# [VENDORS_AUDIT]

What each route would reach, vendor by vendor, for the engine's `vendor` driver once the `tofu` command route is ruled out: route A speaks the Terraform plugin protocol to each vendor's provider binary, and route B owns a client per vendor generated from that vendor's API description. Twenty-seven vendors are read: the machine vendors of `SHAPE.md` section 03.1 (DigitalOcean, AWS, Azure, Google Cloud, Incus) and Hetzner Cloud, which the owner removed on 2026-11-25 and which stays here as a measured row, then every vendor `providers` names (Cloudflare, Backblaze B2, Doppler, Tailscale) and every one `BRIEF.md` section 07 and `research/integrations.md` bring inside. Facts were read on 2026-11-29: provider versions, dates, protocols, licenses, and resource counts from the OpenTofu and Terraform registry APIs, never memory; repositories, `go.mod` files, READMEs, releases, and open-issue counts from the GitHub API; Rust crates from the crates.io API; each published API description downloaded and counted with `jq`; and vendor documents read through Exa. Each row names its source by `[Sxx]` of section 09, and a fact no source settles is marked unresolved.

## [01]-[QUESTION]

Route A owns a gRPC client of the plugin protocol (versions 5 and 6), starts each provider binary, and calls `GetProviderSchema`, `PlanResourceChange`, `ApplyResourceChange`, `ReadResource`, and `ImportResourceState`; the provider holds every vendor's create, read, update, delete, and import logic. Route B owns, per vendor, a Rust client generated from the vendor's description, and the engine holds that logic itself.

Ratings, one per route and vendor:
- Full: the route reaches every resource Zirbana's use of the vendor needs, through a source the vendor maintains and released in the last six months
- Partly: the route reaches some of them, or reaches them through a source that is stale, community-held, pre-1.0, or missing part of the surface
- None: no maintained source exists for the route

Resource and operation counts measure reach, not quality; quality is read from issue trackers, each vendor's own use of its source, and how much a peer generator patches it.

## [02]-[DESCRIPTIONS]

API descriptions, counted from the downloaded file (`paths`, and `get`, `put`, `post`, `patch`, `delete` operations):

| [INDEX] | [VENDOR]      | [FORMAT]                                            |                                         [SIZE] |
| :-----: | :------------ | :-------------------------------------------------- | ---------------------------------------------: |
|  [01]   | DigitalOcean  | OpenAPI 3.0.0                                       |                             642 paths, 935 ops |
|  [02]   | Hetzner Cloud | OpenAPI 3.1.2                                       |                             152 paths, 190 ops |
|  [03]   | AWS           | Smithy 2.0 JSON AST                                 |                            EC2: 861 operations |
|  [04]   | Azure         | Swagger 2.0, written in TypeSpec for newer services |         Compute 2026-04-01: 143 paths, 205 ops |
|  [05]   | Google Cloud  | Discovery JSON and protocol buffers                 |                      Compute v1: 1,018 methods |
|  [06]   | Incus         | Swagger 2.0                                         |                             160 paths, 301 ops |
|  [07]   | Cloudflare    | OpenAPI 3.0.3                                       |          2,453 paths, 3,951 ops, 7,241 schemas |
|  [08]   | Backblaze B2  | OpenAPI 3.0.0, one operation per page               |                                     Unresolved |
|  [09]   | Doppler       | OpenAPI 3.1 snippets, one per page                  |                     83 paths, 141 ops (merged) |
|  [10]   | Infisical     | OpenAPI 3.0.3                                       |                         1,700 paths, 2,669 ops |
|  [11]   | 1Password     | OpenAPI 3.0.2                                       |                               11 paths, 15 ops |
|  [12]   | Tailscale     | OpenAPI 3.1.0                                       |                               60 paths, 93 ops |
|  [13]   | Fly.io        | OpenAPI 3.1.0 for Machines, GraphQL for the rest    |                              73 paths, 104 ops |
|  [14]   | Vercel        | OpenAPI 3.0.3                                       |                    356 paths, 489 ops, 12.5 MB |
|  [15]   | Neon          | OpenAPI 3.0.3                                       |                             132 paths, 195 ops |
|  [16]   | Supabase      | OpenAPI 3.0.0                                       |                             116 paths, 173 ops |
|  [17]   | Upstash       | OpenAPI 3.0.4                                       |                               57 paths, 64 ops |
|  [18]   | GitHub        | OpenAPI 3.0.3 and 3.1                               |                           842 paths, 1,281 ops |
|  [19]   | Stripe        | OpenAPI 3.0.0                                       |                             471 paths, 653 ops |
|  [20]   | Resend        | OpenAPI 3.1.2                                       |                              91 paths, 144 ops |
|  [21]   | Postmark      | Swagger 2.0                                         |                                38 and 14 paths |
|  [22]   | Amazon SES    | Smithy 2.0 JSON AST                                 |                                 117 operations |
|  [23]   | Twilio        | OpenAPI 3.0.1 to 3.0.3                              |                           912 paths, 1,595 ops |
|  [24]   | APNs          | None                                                |                                           None |
|  [25]   | FCM           | Google discovery                                    |                       One resource, `projects` |
|  [26]   | Sentry        | OpenAPI 3.0.3                                       |                             192 paths, 295 ops |
|  [27]   | Grafana Cloud | OpenAPI 3.0.3, 2 documents                          | 211 paths, 318 ops; Cloud API 35 paths, 56 ops |
|  [28]   | Better Stack  | None                                                |                                           None |

Update date and sources of each description:

| [INDEX] | [VENDOR]      | [UPDATED]           |        [SOURCE]         |
| :-----: | :------------ | :------------------ | :---------------------: |
|  [01]   | DigitalOcean  | 2026-11-27          |      S06, S07, S57      |
|  [02]   | Hetzner Cloud | 2026-11-23          |      S08, S09, S57      |
|  [03]   | AWS           | 2026-11-29          |   S10, S11, S12, S57    |
|  [04]   | Azure         | 2026-11-27          |      S14, S57, S58      |
|  [05]   | Google Cloud  | 2026-11-27          | S17, S18, S20, S21, S57 |
|  [06]   | Incus         | 2026-11-27          |           S22           |
|  [07]   | Cloudflare    | 2026-11-27          |      S23, S26, S57      |
|  [08]   | Backblaze B2  | Unresolved per page |           S27           |
|  [09]   | Doppler       | Mirror daily        |      S29, S30, S31      |
|  [10]   | Infisical     | Live                |           S32           |
|  [11]   | 1Password     | 2023-07-11          |        S33, S34         |
|  [12]   | Tailscale     | Live                |        S35, S57         |
|  [13]   | Fly.io        | 2026-11-23          |      S36, S37, S57      |
|  [14]   | Vercel        | 2026-11-30          |           S38           |
|  [15]   | Neon          | 2026-11-27          |        S39, S57         |
|  [16]   | Supabase      | Live                |           S40           |
|  [17]   | Upstash       | Live                |           S41           |
|  [18]   | GitHub        | 2026-11-26          |           S42           |
|  [19]   | Stripe        | 2026-11-19          |        S43, S44         |
|  [20]   | Resend        | 2026-11-27          |        S45, S57         |
|  [21]   | Postmark      | 2026-11-12          |           S46           |
|  [22]   | Amazon SES    | 2026-11-29          |        S10, S47         |
|  [23]   | Twilio        | 2026-11-17          |           S48           |
|  [24]   | APNs          | None                |           S50           |
|  [25]   | FCM           | Live                |           S51           |
|  [26]   | Sentry        | 2026-11-14          |        S52, S53         |
|  [27]   | Grafana Cloud | 2026-11-26          |        S54, S55         |
|  [28]   | Better Stack  | None                |           S56           |

[WHERE]:
- DigitalOcean: `digitalocean/openapi`, bundled at `spec-ci/DigitalOcean-public.v2.yaml`
- Hetzner Cloud: `docs.hetzner.cloud/cloud.spec.json`, titled the official documentation
- AWS: `aws/api-models-aws`, 452 service models, daily; CloudFormation registry schemas, 1,930 resource types
- Azure: `Azure/azure-rest-api-specs`, 320 service folders
- Google Cloud: `googleapis.com/discovery/v1/apis` (528 APIs, 316 preferred), `googleapis/googleapis`
- Incus: `lxc/incus` `doc/rest-api.yaml`, emitted from `swagger:operation` annotations in `incusd`
- Cloudflare: `cloudflare/api-schemas`
- Backblaze B2: Each `backblaze.com/apidocs` page embeds its operation as "B2 Native API" 3.0.0
- Doppler: `docs.doppler.com` reference pages, no first-party file; a mirror merges them
- Infisical: `app.infisical.com/api/docs/json`, emitted by the server
- 1Password: `1Password/connect` `docs/openapi/spec.yaml` 1.7.1 (2023-07-11); `1password.dev` serves 1.8.1
- Tailscale: `api.tailscale.com/api/v2?outputOpenapiSchema=true`, served by the API
- Fly.io: `docs.machines.dev/openapi.json`
- Vercel: `openapi.vercel.sh`
- Neon: `neon.tech/api_spec/release/v2.json`
- Supabase: `api.supabase.com/api/v1-json`
- Upstash: `upstash.com/docs/devops/developer-api/openapi.yaml`, named in `/.well-known/api-catalog`
- GitHub: `github/rest-api-description`
- Stripe: `stripe/openapi` `latest/openapi.spec3.sdk.json`
- Resend: `resend/resend-openapi`
- Postmark: `postmarkapp.com/swagger/server.yml` and `account.yml`
- Amazon SES: `api-models-aws` `sesv2` 2019-09-27
- Twilio: `twilio/twilio-oai` `spec/json`, 60 files, release 2.11.1
- APNs: Apple's documentation in prose
- FCM: `fcm.googleapis.com/$discovery/rest?version=v1`
- Sentry: `getsentry/sentry-api-schema`, archived, now `static/packages/api` of `getsentry/sentry`
- Grafana Cloud: Stack HTTP API `grafana/grafana` `public/openapi3.json`; Cloud API `grafana.com/api/openapi.json`
- Better Stack: JSON:API documented in prose; third-party descriptions alone, one disclaiming the vendor

[COMPLETE_AND_CORRECT]:
- DigitalOcean: 10 open issues, and a peer adds App Platform's scheduled jobs, which the description predates
  - 192 operations removed with no `deprecated` mark first (#1285)
  - Referenced file that does not exist (#1119)
  - Undescribed response fields (#1186)
- Hetzner Cloud:
  - Snapshot of 2026-11-24 dropped placeholder `4xx` and `5xx` responses from every operation, 380 changes API Drifter counts as breaking
  - Peer adds typed quota errors in 8 files
- AWS: Source of every AWS SDK; a peer adds typed errors in 377 files
- Azure: 1,837 open issues and pull requests; a peer patches 325 files
- Google Cloud:
  - Peer patches 384 files
  - Pulumi's provider generated from discovery documents is unmaintained, its users sent to the bridged Terraform provider
- Incus: Unresolved: no issue label separates description faults
- Cloudflare:
  - 18 open issues asking to settle contracts (a route missing `/billing`, #58; omitted fields, #59)
  - Peer patches 3,022 files, mostly renames and typed errors
- Backblaze B2: No single file found, unresolved whether one exists
- Doppler:
  - Doppler called its file "auto-generated from our API documentation" (2023), and a user found service-token IP lists undocumented
  - Peer patches 9 files
- Infisical: Every schema inline, 0 named components
- 1Password: Connect alone; the service-account API its SDKs call has no description, the SDKs running a shipped `core.wasm`
- Tailscale: Peer patches 11 files
- Fly.io: Organizations and custom networks need GraphQL, which Fly calls an internal interface; a peer patches 36 files
- Vercel: 22 open SDK issues: an unsatisfiable `createRecord` schema (#411), equivalent templated paths (#420), an enum value added unannounced (#299)
- Neon: Peer patches 7 files
- Supabase: CLI carries `openapi-overrides.json`     because the generated schema is stricter than the real API
- Upstash: Unresolved
- GitHub: 160 of 194 open issues are titled Schema Inaccuracy
- Stripe: 18 open issues: a field in milliseconds typed as seconds (#210), missing variants (#209), `anyOf` for `oneOf` (#173); idempotency keys named only in prose
- Resend: 1 open issue; a peer patches 6 files
- Postmark: Unresolved
- Amazon SES: As row [03]
- Twilio: 31 open issues: an `ETag` longer than the `If-Match` that must echo it (#175), inline error envelopes (#173)
- APNs: None
- FCM: As row [05]
- Sentry: Terraform provider keeps its own     34-path description beside it
- Grafana Cloud: Grafana lists the Cloud API's "approved, static endpoints" alone; k6 and SLO each keep a further description
- Better Stack: None

[VENDOR_GENERATES_FROM_IT]:
- DigitalOcean: `pydo` generated from it, pinned by `DO_OPENAPI_COMMIT_SHA.txt`; `godo` and the provider hand-written
- Hetzner Cloud: `hcloud-go` and `hcloud-python` hand-written
- AWS: Every AWS SDK, `aws-sdk-rust` by `smithy-rs`
- Azure: SDK settings beside each service (`readme.go.md`, `readme.python.md`, and more), Azure Service Operator's resources, Pulumi `azure-native`
- Google Cloud: `google-cloud-rust` and `google-api-go-client` generated; the Terraform provider generated from hand-written resource YAML
- Incus: Go client in the repository hand-written
- Cloudflare: TypeScript, Python, Go SDKs and the Terraform provider, by Stainless
- Backblaze B2: `b2-sdk-python` and `blazer`: generation unresolved
- Doppler: `node-sdk` and `python-sdk` generated by liblab 1.1.43 on 2024-04-03, unchanged since
- Infisical: No generator marker in its SDK repositories
- 1Password: `connect-sdk-go` hand-written
- Tailscale: `tailscale-client-go-v2` hand-written
- Fly.io: `fly-go`: GraphQL through `genqlient`, Machines generation unresolved
- Vercel: `@vercel/sdk` by Speakeasy
- Neon: `neon-sdk-go` (community) generated; Neon's TypeScript SDK generation unresolved
- Supabase: CLI's client by `oapi-codegen`, which the provider imports
- Upstash: None found
- GitHub: Octokit's types generated; `go-github` hand-written
- Stripe: Every official SDK and the Terraform provider, by Stripe's tooling
- Resend: No generator marker in `resend-node` or `resend-rust`
- Postmark: Unresolved
- Amazon SES: `aws-sdk-sesv2`
- Twilio: Every helper library, by `twilio-oai-generator`
- APNs: None
- FCM: `google-fcm1` (community) by `google-apis-rs`
- Sentry: `@sentry/api` TypeScript client generated
- Grafana Cloud: `grafana-openapi-client-go` by go-swagger, the Cloud API client by OpenAPI Generator
- Better Stack: None

## [03]-[SDKS]

Official SDKs and the Rust crate route B would take or replace, versions from crates.io:

| [INDEX] | [VENDOR]      | [OFFICIAL_SDKS]                                              | [SOURCE] |
| :-----: | :------------ | :----------------------------------------------------------- | :------: |
|  [01]   | DigitalOcean  | Go `godo`, Python `pydo`                                     | S05, S06 |
|  [02]   | Hetzner Cloud | Go, Python                                                   | S05, S08 |
|  [03]   | AWS           | Every major language                                         | S05, S12 |
|  [04]   | Azure         | Every major language                                         | S05, S16 |
|  [05]   | Google Cloud  | Every major language                                         | S05, S18 |
|  [06]   | Incus         | Go client                                                    |   S05    |
|  [07]   | Cloudflare    | TypeScript, Python, Go                                       | S05, S26 |
|  [08]   | Backblaze B2  | Python `b2sdk`, Go `blazer`                                  |   S05    |
|  [09]   | Doppler       | Node, Python (2024-04)                                       | S05, S31 |
|  [10]   | Infisical     | Node, Go, Rust                                               |   S05    |
|  [11]   | 1Password     | Go, JavaScript, Python over one core                         | S05, S34 |
|  [12]   | Tailscale     | Go `tailscale-client-go-v2`                                  |   S05    |
|  [13]   | Fly.io        | Go `fly-go`                                                  |   S05    |
|  [14]   | Vercel        | TypeScript `@vercel/sdk`                                     | S05, S38 |
|  [15]   | Neon          | TypeScript                                                   | S05, S39 |
|  [16]   | Supabase      | JavaScript client; the CLI's Go client of the Management API | S05, S40 |
|  [17]   | Upstash       | None for the Developer API                                   |   S05    |
|  [18]   | GitHub        | Octokit (`octokit.js`)                                       | S05, S42 |
|  [19]   | Stripe        | Ruby, Python, PHP, Java, Node, Go, .NET                      | S05, S43 |
|  [20]   | Resend        | Node, Rust, and others                                       | S05, S45 |
|  [21]   | Postmark      | Unresolved                                                   |   S05    |
|  [22]   | Amazon SES    | Every major language                                         | S05, S12 |
|  [23]   | Twilio        | Node, Python, Java, C#, PHP, Ruby, Go                        | S05, S48 |
|  [24]   | APNs          | None                                                         |   S05    |
|  [25]   | FCM           | Firebase Admin SDKs (unresolved list)                        | S05, S51 |
|  [26]   | Sentry        | `@sentry/api` TypeScript                                     | S05, S52 |
|  [27]   | Grafana Cloud | Go clients of each description                               | S05, S55 |
|  [28]   | Better Stack  | None                                                         |   S05    |

Maker of each Rust crate:

| [INDEX] | [VENDOR]      | [RUST_MADE_BY]                                                                        |
| :-----: | :------------ | :------------------------------------------------------------------------------------ |
|  [01]   | DigitalOcean  | Hand-written, community                                                               |
|  [02]   | Hetzner Cloud | OpenAPI Generator over an unofficial description, `MaximilianKoestler/hcloud-openapi` |
|  [03]   | AWS           | `smithy-rs` from the Smithy models                                                    |
|  [04]   | Azure         | Generated bindings in their time; no management crate now                             |
|  [05]   | Google Cloud  | Generated in `google-cloud-rust`                                                      |
|  [06]   | Incus         | None                                                                                  |
|  [07]   | Cloudflare    | Hand-written                                                                          |
|  [08]   | Backblaze B2  | Hand-written, community                                                               |
|  [09]   | Doppler       | None                                                                                  |
|  [10]   | Infisical     | No generator marker                                                                   |
|  [11]   | 1Password     | Core is Rust compiled to WASM inside each SDK (unresolved source language)            |
|  [12]   | Tailscale     | None                                                                                  |
|  [13]   | Fly.io        | None                                                                                  |
|  [14]   | Vercel        | None                                                                                  |
|  [15]   | Neon          | None                                                                                  |
|  [16]   | Supabase      | None                                                                                  |
|  [17]   | Upstash       | None                                                                                  |
|  [18]   | GitHub        | Hand-written                                                                          |
|  [19]   | Stripe        | Generated from Stripe's OpenAPI                                                       |
|  [20]   | Resend        | No generator marker                                                                   |
|  [21]   | Postmark      | Hand-written                                                                          |
|  [22]   | Amazon SES    | `smithy-rs`                                                                           |
|  [23]   | Twilio        | Hand-written; libninja                                                                |
|  [24]   | APNs          | Hand-written                                                                          |
|  [25]   | FCM           | `google-apis-rs` from discovery                                                       |
|  [26]   | Sentry        | None                                                                                  |
|  [27]   | Grafana Cloud | None                                                                                  |
|  [28]   | Better Stack  | None                                                                                  |

[RUST]:
- DigitalOcean: None maintained: `digitalocean` 0.1.1 (2020), `digitalocean-api` 0.2.2 (7 recent downloads)
- Hetzner Cloud: `hcloud` 0.27.0 (2026-11-05), unofficial
- AWS: `aws-sdk-ec2` 1.285.0, `aws-sdk-cloudcontrol` 1.124.0, official
- Azure: Data plane alone (`cosmos`, `eventhubs`, `identity`, `keyvault`, `servicebus`, `storage`); `azure_mgmt_compute` 0.21.0 (2024-10-16) no longer released
- Google Cloud: `google-cloud-compute-v1` 4.2.0, `google-cloud-storage` 1.22.0, official
- Incus: None
- Cloudflare: `cloudflare` 0.14.0 (2025-03-13), a work in progress by its README
- Backblaze B2: `backblaze-b2` 0.1.9 (2017), `b2-client` 0.1.3 (2022)
- Doppler: None
- Infisical: `infisical` 0.0.4 (2026-10-21), official
- 1Password: None published
- Tailscale: None for the API; `tailscale` 0.7.1 is a node implementation
- Fly.io: None
- Vercel: `vercel` 0.0.0, a placeholder
- Neon: None
- Supabase: None
- Upstash: None
- GitHub: `octocrab` 0.54.9, community
- Stripe: `async-stripe` 1.0.0-rc.10 (2026-10-26), community
- Resend: `resend-rs` 0.38.0 (2026-11-23), official
- Postmark: `postmark` 2.0.1 (2026-05-28), community
- Amazon SES: `aws-sdk-sesv2` 1.150.0, official
- Twilio: `twilio` 1.1.0 (2024-03), community; `twilio-rs` 0.1.1 (2023) generated
- APNs: `a2` 0.10.0 (2024-05-05), community
- FCM: `google-fcm1` 7.0.0 (2026-01-01), community
- Sentry: None for the API; `sentry` is the error-reporting SDK
- Grafana Cloud: None
- Better Stack: None

## [04]-[PROVIDERS]

Providers each route A would start, from the OpenTofu registry's newest version and the Terraform registry's tier and protocols; framework from each `go.mod`'s direct requirements; open issues and pull requests from GitHub search:

| [INDEX] | [VENDOR]      | [MAINTAINER]                                                     | [NEWEST]             | [DATE]                 |
| :-----: | :------------ | :--------------------------------------------------------------- | :------------------- | :--------------------- |
|  [01]   | DigitalOcean  | DigitalOcean, partner                                            | `v2.109.0`           | 2026-11-20             |
|  [02]   | Hetzner Cloud | Hetzner, partner                                                 | `v1.70.2`            | 2026-10-26             |
|  [03]   | AWS           | HashiCorp, official                                              | `v6.74.0`            | 2026-11-23             |
|  [04]   | AWS           | HashiCorp, official                                              | `v1.111.0`           | 2026-11-23             |
|  [05]   | Azure         | HashiCorp, official                                              | `v5.15.0`            | 2026-11-23             |
|  [06]   | Azure         | Microsoft, partner                                               | `v2.14.0`            | 2026-11-17             |
|  [07]   | Google Cloud  | HashiCorp with Google, official                                  | `v8.12.0`            | 2026-11-17             |
|  [08]   | Incus         | LXC project, community tier                                      | `v1.2.1`             | 2026-10-14             |
|  [09]   | Cloudflare    | Cloudflare, partner                                              | `v5.29.0`            | 2026-11-11             |
|  [10]   | Backblaze B2  | Backblaze, partner                                               | `v0.14.1`            | 2026-10-23             |
|  [11]   | Doppler       | Doppler, community tier                                          | `v1.23.2`            | 2026-11-17             |
|  [12]   | Infisical     | Infisical, community tier                                        | `v0.20.24`           | 2026-11-28             |
|  [13]   | 1Password     | 1Password, partner premier                                       | `v3.4.1`             | 2026-10-26             |
|  [14]   | Tailscale     | Tailscale, community tier                                        | `v0.30.0`            | 2026-11-12             |
|  [15]   | Fly.io        | Fly.io, archived                                                 | `v0.0.23`            | 2023-06-22             |
|  [16]   | Vercel        | Vercel, partner                                                  | `v5.27.1`            | 2026-11-25             |
|  [17]   | Neon          | Neon, community tier, beta                                       | `v0.19.0-beta.4`     | 2026-11-19             |
|  [18]   | Supabase      | Supabase, community tier                                         | `v1.11.1`            | 2026-11-06             |
|  [19]   | Upstash       | Upstash, community tier                                          | `v2.1.0`             | 2025-08-27             |
|  [20]   | GitHub        | `integrations` organization, partner                             | `v6.13.0`            | 2026-07-08             |
|  [21]   | Stripe        | Stripe, partner                                                  | `v0.3.1`             | 2026-11-13             |
|  [22]   | Resend        | Community                                                        | `v2.0.0`             | 2026-10-10             |
|  [23]   | Resend        | Community                                                        | `v1.0.1`, `v0.2.0`   | 2026-03-03, 2026-07-15 |
|  [24]   | Postmark      | Community                                                        | `v0.2.4`             | 2023-06-21             |
|  [25]   | Postmark      | Community, OpenTofu registry alone                               | `v1.2.2`             | 2025-12-03             |
|  [26]   | Amazon SES    | HashiCorp, official                                              | As [03], [04]        | As [03], [04]          |
|  [27]   | Twilio        | Twilio, community tier, a "PILOT" "NOT under active development" | `v0.18.46`           | 2024-06-07             |
|  [28]   | APNs, FCM     | As [07]                                                          | As [07]              | As [07]                |
|  [29]   | Sentry        | Community                                                        | `v0.18.0`            | 2026-11-29             |
|  [30]   | Grafana Cloud | Grafana, partner                                                 | `v4.55.0`            | 2026-11-13             |
|  [31]   | Better Stack  | Better Stack, partner                                            | `v0.22.5`, `v11.5.0` | 2026-11-13, 2026-11-17 |

Protocol, framework, and resources of each provider:

| [INDEX] | [VENDOR]      | [PROTOCOL] | [FRAMEWORK]                |                                                [RESOURCES] |
| :-----: | :------------ | :--------: | :------------------------- | ---------------------------------------------------------: |
|  [01]   | DigitalOcean  |     5      | SDKv2 and Framework, muxed |                                                         78 |
|  [02]   | Hetzner Cloud |     5      | SDKv2 and Framework, muxed |                                                         29 |
|  [03]   | AWS           |     5      | SDKv2 and Framework, muxed |                                                      1,765 |
|  [04]   | AWS           |     6      | Framework                  |                                                      1,768 |
|  [05]   | Azure         |     5      | SDKv2 and Framework, muxed |                                                      1,114 |
|  [06]   | Azure         |     5      | Framework                  |                  Generic over any ARM type, 683 type pages |
|  [07]   | Google Cloud  |     5      | SDKv2 and Framework, muxed |                                                      1,205 |
|  [08]   | Incus         |     5      | Framework                  |                                                         21 |
|  [09]   | Cloudflare    |     6      | Framework                  |                                                        289 |
|  [10]   | Backblaze B2  |     5      | SDKv2                      |                                                          4 |
|  [11]   | Doppler       |     5      | SDKv2                      |                                                         79 |
|  [12]   | Infisical     |     6      | Framework                  |                                                        169 |
|  [13]   | 1Password     |     6      | Framework                  |                                     1 (`onepassword_item`) |
|  [14]   | Tailscale     |     5      | Framework                  |                                                         20 |
|  [15]   | Fly.io        |     6      | Framework                  |                                                          5 |
|  [16]   | Vercel        |     6      | Framework                  |                                                         71 |
|  [17]   | Neon          |     6      | Framework                  |                                                         27 |
|  [18]   | Supabase      |     6      | Framework                  |                                                          7 |
|  [19]   | Upstash       |     5      | SDKv2                      |                                                          9 |
|  [20]   | GitHub        |     5      | SDKv2                      |                                                         88 |
|  [21]   | Stripe        |     6      | Framework                  | 49, by its `docs/resources`; the OpenTofu index lists none |
|  [22]   | Resend        |     6      | Framework                  |                                                          6 |
|  [23]   | Resend        |     5      | Framework                  |                                                       3, 3 |
|  [24]   | Postmark      |     5      | SDKv2                      |                                                          3 |
|  [25]   | Postmark      | Unresolved | Unresolved                 |                                                          4 |
|  [26]   | Amazon SES    |    5, 6    | As [03], [04]              |                  28 `ses` and `sesv2`; 22 `AWS::SES` types |
|  [27]   | Twilio        |     5      | SDKv2                      |                                         164 resource names |
|  [28]   | APNs, FCM     |     5      | As [07]                    |                                        No sending resource |
|  [29]   | Sentry        |     6      | SDKv2 and Framework, muxed |                                                         28 |
|  [30]   | Grafana Cloud |     5      | SDKv2 and Framework, muxed |                                                        130 |
|  [31]   | Better Stack  |     5      | SDKv2                      |                                                     33, 24 |

License, open issues and pull requests, and sources of each provider:

| [INDEX] | [VENDOR]      | [LICENSE]                                             |   [ISSUES_PRS] |        [SOURCE]         |
| :-----: | :------------ | :---------------------------------------------------- | -------------: | :---------------------: |
|  [01]   | DigitalOcean  | MPL-2.0                                               |       166 / 50 |   S01, S02, S03, S04    |
|  [02]   | Hetzner Cloud | MPL-2.0                                               |         53 / 9 |   S01, S02, S03, S04    |
|  [03]   | AWS           | MPL-2.0                                               |  2,825 / 1,140 |   S01, S02, S03, S04    |
|  [04]   | AWS           | MPL-2.0                                               |       401 / 21 |      S01, S02, S59      |
|  [05]   | Azure         | MPL-2.0                                               |    2,562 / 466 |   S01, S02, S03, S04    |
|  [06]   | Azure         | MPL-2.0                                               |        56 / 24 |      S01, S02, S03      |
|  [07]   | Google Cloud  | MPL-2.0                                               |     2,335 / 13 |   S01, S02, S03, S20    |
|  [08]   | Incus         | MPL-2.0                                               |         19 / 1 |   S01, S02, S03, S04    |
|  [09]   | Cloudflare    | Apache-2.0                                            |         41 / 8 |   S01, S02, S03, S24    |
|  [10]   | Backblaze B2  | MIT by registry, none asserted on GitHub              |        29 / 11 |   S01, S02, S03, S28    |
|  [11]   | Doppler       | Apache-2.0                                            |         25 / 5 |   S01, S02, S03, S04    |
|  [12]   | Infisical     | MPL-2.0                                               |        39 / 28 |   S01, S02, S03, S04    |
|  [13]   | 1Password     | MIT                                                   |        36 / 21 |      S01, S02, S03      |
|  [14]   | Tailscale     | MIT                                                   |        48 / 17 |   S01, S02, S03, S04    |
|  [15]   | Fly.io        | BSD-3-Clause                                          |        36 / 16 |   S01, S02, S03, S04    |
|  [16]   | Vercel        | MPL-2.0                                               |          2 / 9 |   S01, S02, S03, S04    |
|  [17]   | Neon          | Apache-2.0                                            |         1 / 13 |   S01, S02, S03, S04    |
|  [18]   | Supabase      | MPL-2.0 by registry, MIT on GitHub                    |         6 / 19 | S01, S02, S03, S04, S40 |
|  [19]   | Upstash       | MIT                                                   |          1 / 0 |   S01, S02, S03, S04    |
|  [20]   | GitHub        | MIT                                                   |       240 / 75 |   S01, S02, S03, S04    |
|  [21]   | Stripe        | None stated: no license file, none on either registry | 5 / unresolved |      S02, S03, S44      |
|  [22]   | Resend        | MPL-2.0                                               |          0 / 0 |   S01, S02, S03, S04    |
|  [23]   | Resend        | MPL-2.0                                               |   0 / 8, 0 / 1 |      S01, S02, S04      |
|  [24]   | Postmark      | MIT                                                   |          7 / 0 |   S01, S02, S03, S04    |
|  [25]   | Postmark      | MIT                                                   |     Unresolved |           S01           |
|  [26]   | Amazon SES    | MPL-2.0                                               |        As [03] |        S01, S11         |
|  [27]   | Twilio        | MIT                                                   |         22 / 4 | S01, S02, S03, S04, S48 |
|  [28]   | APNs, FCM     | MPL-2.0                                               |        As [07] |           S01           |
|  [29]   | Sentry        | MIT                                                   |         35 / 7 | S01, S02, S03, S04, S53 |
|  [30]   | Grafana Cloud | MPL-2.0                                               |       154 / 94 | S01, S02, S03, S04, S55 |
|  [31]   | Better Stack  | Apache-2.0                                            |   8 / 0, 1 / 1 |   S01, S02, S03, S04    |

[ADDRESS]:
- DigitalOcean [01]: `digitalocean/digitalocean`
- Hetzner Cloud [02]: `hetznercloud/hcloud`
- AWS [03]: `hashicorp/aws`
- AWS [04]: `hashicorp/awscc`
- Azure [05]: `hashicorp/azurerm`
- Azure [06]: `azure/azapi`
- Google Cloud [07]: `hashicorp/google`
- Incus [08]: `lxc/incus`
- Cloudflare [09]: `cloudflare/cloudflare`
- Backblaze B2 [10]: `backblaze/b2`
- Doppler [11]: `dopplerhq/doppler`
- Infisical [12]: `infisical/infisical`
- 1Password [13]: `1password/onepassword`
- Tailscale [14]: `tailscale/tailscale`
- Fly.io [15]: `fly-apps/fly`
- Vercel [16]: `vercel/vercel`
- Neon [17]: `neondatabase/neon`
- Supabase [18]: `supabase/supabase`
- Upstash [19]: `upstash/upstash`
- GitHub [20]: `integrations/github`
- Stripe [21]: `stripe/stripe`
- Resend [22]: `softwarehuset-com/resend`
- Resend [23]: `y0n0zawa/resend`, `jhoward321/resend`
- Postmark [24]: `shebang-labs/postmark`
- Postmark [25]: `edbo/postmark`
- Amazon SES [26]: `hashicorp/aws`, `hashicorp/awscc`
- Twilio [27]: `twilio/twilio`
- APNs, FCM [28]: None for APNs; `hashicorp/google` holds `firebase_*` projects and apps
- Sentry [29]: `jianyuan/sentry`
- Grafana Cloud [30]: `grafana/grafana`
- Better Stack [31]: `betterstackhq/better-uptime`, `betterstackhq/logtail`

[MADE]:
- DigitalOcean [01]: Hand-written over `godo`
- Hetzner Cloud [02]: Hand-written over `hcloud-go`
- AWS [03]: Hand-written, its generated share unresolved
- AWS [04]: Generated weekly from CloudFormation schemas over Cloud Control
- Azure [05]: Hand-written over `hashicorp/go-azure-sdk`
- Azure [06]: Generic
- Google Cloud [07]: Magic Modules: 194 product YAML folders, 183 hand-written service folders
- Incus [08]: Hand-written over the Incus client, data sources generated by its own tool
- Cloudflare [09]: Generated by Stainless from Cloudflare's OpenAPI; community pull requests refused
- Backblaze B2 [10]: Go binary embedding the Python `b2sdk`
- Doppler [11]: Hand-written client in the repository
- Infisical [12]: Hand-written over `infisical/go-sdk`
- 1Password [13]: Hand-written over `connect-sdk-go` and `onepassword-sdk-go`
- Tailscale [14]: Hand-written over `tailscale-client-go-v2`
- Fly.io [15]: Hand-written over GraphQL
- Vercel [16]: Hand-written client in the repository
- Neon [17]: Continues `kislerdm/neon` (archived 2026-09), over `neon-sdk-go`
- Supabase [18]: Over the CLI's generated client
- Upstash [19]: Hand-written
- GitHub [20]: Hand-written over `go-github`
- Stripe [21]: Generated by Stripe's tooling from OpenAPI `v2596`
- Resend [22]: Hand-written
- Resend [23]: Hand-written
- Postmark [24]: Hand-written
- Postmark [25]: Unresolved
- Amazon SES [26]: As [03], [04]
- Twilio [27]: Generated by OpenAPI Generator from `twilio-oai`
- APNs, FCM [28]: As [07]
- Sentry [29]: Hand-written over `go-sentry`, and `oapi-codegen` over its own 34-path description
- Grafana Cloud [30]: Hand-written over four generated Go clients
- Better Stack [31]: Hand-written

Protocols across the 26 providers a first choice of each vendor would start (rows [01], [02], [03], [05], [07] to [22], [24], [27], [29] to [31]): 16 speak version 5 and 10 speak version 6, so route A owns both clients. Every provider read is under MPL-2.0, MIT, Apache-2.0, or BSD-3-Clause except Stripe's, which states none.

## [05]-[SEMANTICS]

How each API behaves under create, read, update, delete, and import, from counts over the downloaded description (operations naming an idempotency header, paths under `/actions`, responses `202`) and the vendor's documents:

| [INDEX] | [VENDOR]      | [CONSISTENCY]                                         |   [SOURCE]    |
| :-----: | :------------ | :---------------------------------------------------- | :-----------: |
|  [01]   | DigitalOcean  | Unresolved                                            |      S06      |
|  [02]   | Hetzner Cloud | Unresolved                                            |      S08      |
|  [03]   | AWS           | EC2 eventually consistent by its documentation        | S10, S11, S13 |
|  [04]   | Azure         | Unresolved                                            |   S14, S15    |
|  [05]   | Google Cloud  | Unresolved                                            | S17, S19, S20 |
|  [06]   | Incus         | One daemon or cluster, unresolved                     |      S22      |
|  [07]   | Cloudflare    | Unresolved                                            |   S23, S25    |
|  [08]   | Backblaze B2  | Unresolved                                            |      S27      |
|  [09]   | Doppler       | Unresolved                                            |      S30      |
|  [10]   | Infisical     | Unresolved                                            |      S32      |
|  [11]   | 1Password     | Connect server's cache, unresolved                    |      S33      |
|  [12]   | Tailscale     | Unresolved                                            |      S35      |
|  [13]   | Fly.io        | Unresolved                                            |   S36, S37    |
|  [14]   | Vercel        | Unresolved                                            |      S38      |
|  [15]   | Neon          | Changes visible only after their operations finish    |      S39      |
|  [16]   | Supabase      | Unresolved                                            |      S40      |
|  [17]   | Upstash       | Unresolved                                            |      S41      |
|  [18]   | GitHub        | Unresolved                                            |      S42      |
|  [19]   | Stripe        | Unresolved                                            |      S43      |
|  [20]   | Resend        | Domain verification waits on DNS, unresolved timing   |      S45      |
|  [21]   | Postmark      | Unresolved                                            |      S46      |
|  [22]   | Amazon SES    | Identity verification waits on DNS, unresolved timing |      S47      |
|  [23]   | Twilio        | Unresolved                                            |   S48, S49    |
|  [24]   | APNs          | Not applicable                                        |      S50      |
|  [25]   | FCM           | Not applicable                                        |      S51      |
|  [26]   | Sentry        | Unresolved                                            |      S52      |
|  [27]   | Grafana Cloud | Unresolved                                            |      S54      |
|  [28]   | Better Stack  | Unresolved                                            |      S56      |

[STYLE]:
- DigitalOcean: Imperative REST, objects plus action endpoints
- Hetzner Cloud: Imperative REST, objects plus action endpoints
- AWS: Imperative RPC per service; Cloud Control a uniform create, read, update, delete, list over CloudFormation schemas
- Azure: Declarative ARM: `PUT` creates or replaces at a caller-named ID, `GET` reads, `DELETE` removes
- Google Cloud: Resource-oriented by AIP: insert, get, patch, delete per collection
- Incus: Imperative REST, `PUT` replaces and `PATCH` merges
- Cloudflare: REST, synchronous for most objects
- Backblaze B2: RPC `b2_*` calls
- Doppler: REST
- Infisical: REST
- 1Password: Connect REST over vaults and items
- Tailscale: REST; the policy file is one document
- Fly.io: Machines REST, GraphQL beside it
- Vercel: REST under versioned paths (`/v13/...`)
- Neon: REST whose changes return operations
- Supabase: REST
- Upstash: REST
- GitHub: REST beside GraphQL
- Stripe: REST, form-encoded `POST` for create and update, no `PUT`
- Resend: REST
- Postmark: REST
- Amazon SES: RPC
- Twilio: REST, form-encoded
- APNs: HTTP/2 send
- FCM: REST send
- Sentry: REST
- Grafana Cloud: REST over 2 hosts, the Cloud API and each stack
- Better Stack: JSON:API REST

[IDEMPOTENCY]:
- DigitalOcean: 1 operation names `Idempotency-Key`
- Hetzner Cloud: None named
- AWS: 112 idempotency-token members in EC2
- Azure: Caller-named IDs (Compute: 21 `PUT`, 21 `DELETE`)
- Google Cloud: 491 of 1,018 Compute methods take `requestId`
- Incus: None named
- Cloudflare: 5 operations name `Idempotency-Key` (account create, Worker imports)
- Backblaze B2: None found
- Doppler: None named
- Infisical: None named
- 1Password: None named
- Tailscale: None named
- Fly.io: 1 mention of `idempotency_key`
- Vercel: None named
- Neon: None named
- Supabase: 2 mentions of `Idempotency-Key`
- Upstash: None named
- GitHub: None named
- Stripe: Keys named in prose; the header absent from operations, so a generated client adds it
- Resend: 6 mentions of `Idempotency-Key`
- Postmark: None named
- Amazon SES: 0 idempotency tokens
- Twilio: Error 17534 shows `Idempotency-Key` on some APIs, which ones unresolved
- APNs: Not applicable
- FCM: Not applicable
- Sentry: None named
- Grafana Cloud: None named
- Better Stack: None documented

[LONG_RUNNING]:
- DigitalOcean: 16 action paths, 46 responses `202`; resizes and power changes are actions, not updates
- Hetzner Cloud: 111 action paths; each change returns an action to poll
- AWS: 32 EC2 waiters; Cloud Control returns a progress event to poll
- Azure: 94 of 205 Compute operations marked `x-ms-long-running-operation`, polled through `Azure-AsyncOperation` or `Location`
- Google Cloud: 517 of 1,018 Compute methods return an `Operation`
- Incus: 42 responses `202`, background operations with `/operations/{id}/wait`
- Cloudflare: 73 responses `202`
- Backblaze B2: None found
- Doppler: None found
- Infisical: 5 responses `202`
- 1Password: None
- Tailscale: 1 response `202`
- Fly.io: 3 responses `202`; a `wait` endpoint per Machine
- Vercel: 13 responses `202`
- Neon: Operations polled before a dependent request, by Neon's documents
- Supabase: None found; project provisioning unresolved
- Upstash: None
- GitHub: 40 responses `202`
- Stripe: None
- Resend: 1 response `202`
- Postmark: None
- Amazon SES: 0 waiters
- Twilio: Conversation Orchestrator answers `202` and runs in the background
- APNs: None
- FCM: None
- Sentry: 7 responses `202`
- Grafana Cloud: 20 responses `202` on the stack API
- Better Stack: None documented

[MAPPING]:
- DigitalOcean: Medium: create returns before the Droplet is active, and an update is a chain of actions
- Hetzner Cloud: Medium, as DigitalOcean
- AWS: High per service API; low through Cloud Control, where 1,829 of 1,930 types have handlers and 1,581 all five
- Azure: Low: one model across services, 3 header models of long-running operations
- Google Cloud: High: methods and update masks differ per API, which is why Magic Modules states each resource by hand
- Incus: Low to medium
- Cloudflare: Medium: 2,453 paths of uneven shape, and generated resources still show perpetual diffs (31 issues name one)
- Backblaze B2: Low for its 4 resources
- Doppler: Low
- Infisical: Low to medium; inline schemas give generated types no names
- 1Password: Low, and no vault is created through Connect
- Tailscale: Medium: the policy file is one object many declarations write
- Fly.io: Medium; GraphQL has no stability promise
- Vercel: Medium
- Neon: Medium
- Supabase: Medium
- Upstash: Low
- GitHub: Medium: 842 paths, and 160 open schema faults
- Stripe: Low for the configuration objects Zirbana holds (webhook endpoints, products, prices)
- Resend: Low
- Postmark: Low
- Amazon SES: Low to medium
- Twilio: Medium: 912 paths across 60 files
- APNs: No lifecycle: a person creates the signing key in Apple's developer account, one per environment under team-scoped keys
- FCM: No lifecycle beyond the Firebase project and its service account
- Sentry: Medium
- Grafana Cloud: Medium: a stack's token comes from the Cloud API before the stack API answers
- Better Stack: Low, with no description to generate from

## [06]-[GENERATORS_IN_USE]

Who already generates infrastructure from these descriptions, which shows where route B has been carried to resources and where it failed:

| [INDEX] | [GENERATOR]               | [FROM]                                             | [SOURCE] |
| :-----: | :------------------------ | :------------------------------------------------- | :------: |
|  [01]   | `hashicorp/awscc`         | CloudFormation registry schemas over Cloud Control | S11, S59 |
|  [02]   | Pulumi `aws-native`       | Same schemas                                       |   S58    |
|  [03]   | Azure Service Operator v2 | `azure-rest-api-specs`                             |   S58    |
|  [04]   | Pulumi `azure-native`     | `azure-rest-api-specs`                             |   S58    |
|  [05]   | Pulumi `google-native`    | Google discovery documents                         |   S21    |
|  [06]   | Magic Modules             | Hand-written YAML per resource                     |   S20    |
|  [07]   | Stainless for Cloudflare  | `cloudflare/api-schemas`                           | S24, S25 |
|  [08]   | Stripe's tooling          | `stripe/openapi`                                   |   S44    |
|  [09]   | `twilio-oai-generator`    | `twilio-oai`                                       |   S48    |
|  [10]   | `distilled` (Alchemy)     | Every description above, converted to Smithy       |   S57    |

State of each generator:

| [INDEX] | [GENERATOR]               | [STATE]                                                     |
| :-----: | :------------------------ | :---------------------------------------------------------- |
|  [01]   | `hashicorp/awscc`         | `v1.111.0`, weekly                                          |
|  [02]   | Pulumi `aws-native`       | `v1.86.0` (2026-11-18)                                      |
|  [03]   | Azure Service Operator v2 | `v2.22.0` (2026-10-30)                                      |
|  [04]   | Pulumi `azure-native`     | `v3.32.0` (2026-11-19)                                      |
|  [05]   | Pulumi `google-native`    | Archived, last release v0.32.0 (2023-11-29), "unmaintained" |
|  [06]   | Magic Modules             | Live                                                        |
|  [07]   | Stainless for Cloudflare  | `v5.29.0`                                                   |
|  [08]   | Stripe's tooling          | `v0.3.1`                                                    |
|  [09]   | `twilio-oai-generator`    | Pilot, last release 2024-06-07                              |
|  [10]   | `distilled` (Alchemy)     | Live, Apache-2.0                                            |

[SHOWS]:
- `hashicorp/awscc`: AWS states every resource as one schema with `primaryIdentifier`, `createOnly`, `readOnly`, and handlers, so one generic path reaches 1,768 types
- Pulumi `aws-native`: Second generator over the same schemas
- Azure Service Operator v2: Microsoft generates reconciled resources from the Swagger documents
- Pulumi `azure-native`: Second generator over ARM
- Pulumi `google-native`: Discovery alone did not carry Google's resources; Pulumi sends users to the bridged Terraform provider
- Magic Modules: Google's own route states each resource's mapping by hand on top of the API
- Stainless for Cloudflare: One description drives the SDKs and the provider, and the provider still drifts
- Stripe's tooling: Vendor's own generator reaches     49 resources, pre-1.0
- `twilio-oai-generator`: Generation reached 164 resources and then stopped being maintained
- `distilled` (Alchemy): Patch files per vendor, mostly typed errors and required fields the descriptions omit:
  - Cloudflare 3,022, Google 384, AWS 377, Azure 325, DigitalOcean 43, Fly.io 36, Tailscale 11, GitHub 11
  - Vercel 10, Doppler 9, Hetzner 8, Neon 7, Resend 6, Stripe 5, 1Password 4, Supabase 4

## [07]-[COVERAGE]

### [07.1]-[BY_VENDOR]

| [INDEX] | [VENDOR]      | [ROUTE_A] | [WHY_A]                                                    |
| :-----: | :------------ | :-------- | :--------------------------------------------------------- |
|  [01]   | DigitalOcean  | Full      | Vendor provider, 78 resources, monthly releases            |
|  [02]   | Hetzner Cloud | Full      | Vendor provider, 29 resources                              |
|  [03]   | AWS           | Full      | `aws` and `awscc`, 1,765 and 1,768 resources               |
|  [04]   | Azure         | Full      | `azurerm`, 1,114 resources, and `azapi` over any ARM type  |
|  [05]   | Google Cloud  | Full      | `google`, 1,205 resources                                  |
|  [06]   | Incus         | Full      | LXC's provider, 21 resources                               |
|  [07]   | Cloudflare    | Full      | Vendor provider, 289 resources, generated                  |
|  [08]   | Backblaze B2  | Partly    | 4 resources through an embedded Python SDK                 |
|  [09]   | Doppler       | Full      | Vendor provider, 79 resources                              |
|  [10]   | Infisical     | Full      | Vendor provider, 169 resources                             |
|  [11]   | 1Password     | Partly    | One resource, items alone                                  |
|  [12]   | Tailscale     | Full      | Vendor provider, 20 resources                              |
|  [13]   | Fly.io        | None      | Provider archived in 2023                                  |
|  [14]   | Vercel        | Full      | Vendor provider, 71 resources                              |
|  [15]   | Neon          | Full      | Vendor provider, 27 resources, beta                        |
|  [16]   | Supabase      | Partly    | 7 resources                                                |
|  [17]   | Upstash       | Partly    | 9 resources, last release 2025-08-27                       |
|  [18]   | GitHub        | Full      | 88 resources, last release 2026-07-08                      |
|  [19]   | Stripe        | Partly    | Vendor provider pre-1.0, 49 resources, no license          |
|  [20]   | Resend        | Partly    | Community providers alone, 3 to 6 resources                |
|  [21]   | Postmark      | Partly    | Community providers, 2023 and 2025                         |
|  [22]   | Amazon SES    | Full      | 28 resources in `aws`, 22 types in `awscc`                 |
|  [23]   | Twilio        | Partly    | Vendor pilot, unmaintained since 2024-06                   |
|  [24]   | APNs, FCM     | None      | No push provider; Firebase projects alone through `google` |
|  [25]   | Sentry        | Full      | Community provider, 28 resources, released 2026-11-29      |
|  [26]   | Grafana Cloud | Full      | Vendor provider, 130 resources                             |
|  [27]   | Better Stack  | Full      | Vendor providers, 33 and 24 resources                      |

Route B by vendor:

| [INDEX] | [VENDOR]      | [ROUTE_B] | [WHY_B]                                                                                                  |
| :-----: | :------------ | :-------- | :------------------------------------------------------------------------------------------------------- |
|  [01]   | DigitalOcean  | Full      | Vendor description of 642 paths, generating `pydo`, with drift faults open                               |
|  [02]   | Hetzner Cloud | Full      | Official 3.1 description of 152 paths                                                                    |
|  [03]   | AWS           | Full      | Smithy models and an official generated Rust SDK; Cloud Control gives one generic resource path          |
|  [04]   | Azure         | Full      | Swagger for every service under one ARM model; no Rust management crate, so the client is generated here |
|  [05]   | Google Cloud  | Full      | Discovery documents and an official generated Rust SDK, with the per-resource mapping left to the engine |
|  [06]   | Incus         | Full      | Swagger 2.0 emitted from the daemon's own source                                                         |
|  [07]   | Cloudflare    | Full      | Description that provider and every SDK come from                                                        |
|  [08]   | Backblaze B2  | Partly    | Per-page OpenAPI, no file; buckets also reachable through B2's S3 API                                    |
|  [09]   | Doppler       | Partly    | No first-party file; snippets per page; SDKs stale since 2024                                            |
|  [10]   | Infisical     | Full      | Server-emitted description of 1,700 paths, unnamed schemas                                               |
|  [11]   | 1Password     | Partly    | Connect's 11 paths; the service-account API has no description                                           |
|  [12]   | Tailscale     | Full      | Description served by the API                                                                            |
|  [13]   | Fly.io        | Partly    | Machines described; organizations and networks only in an internal GraphQL                               |
|  [14]   | Vercel        | Full      | Description the vendor's SDK is generated from, with schema faults open                                  |
|  [15]   | Neon          | Full      | Description of 132 paths                                                                                 |
|  [16]   | Supabase      | Full      | Management API description of 116 paths, with known strictness the CLI overrides                         |
|  [17]   | Upstash       | Full      | Official description of 57 paths                                                                         |
|  [18]   | GitHub        | Full      | Description of 842 paths, 160 open schema faults                                                         |
|  [19]   | Stripe        | Full      | Description every Stripe SDK is generated from                                                           |
|  [20]   | Resend        | Full      | Vendor description of 91 paths                                                                           |
|  [21]   | Postmark      | Partly    | Swagger 2.0 of 52 paths, its maintenance unresolved                                                      |
|  [22]   | Amazon SES    | Full      | Smithy `sesv2` and an official Rust crate                                                                |
|  [23]   | Twilio        | Full      | Description every helper library is generated from                                                       |
|  [24]   | APNs, FCM     | Partly    | FCM described by discovery; APNs not described                                                           |
|  [25]   | Sentry        | Partly    | Public endpoints alone; the provider needed its own description                                          |
|  [26]   | Grafana Cloud | Partly    | Stack API full, Cloud API limited to approved endpoints                                                  |
|  [27]   | Better Stack  | None      | No description                                                                                           |

### [07.2]-[TALLY]

| [INDEX] | [ROUTE]              | [FULL] | [PARTLY] | [NONE] |
| :-----: | :------------------- | -----: | -------: | -----: |
|  [01]   | A, provider protocol |     17 |        8 |      2 |
|  [02]   | B, generated client  |     18 |        8 |      1 |

Route A full: DigitalOcean, Hetzner Cloud, AWS, Azure, Google Cloud, Incus, Cloudflare, Doppler, Infisical, Tailscale, Vercel, Neon, GitHub, Amazon SES, Sentry, Grafana Cloud, Better Stack. Partly: Backblaze B2, 1Password, Supabase, Upstash, Stripe, Resend, Postmark, Twilio. None: Fly.io, APNs and FCM.

Route B full: DigitalOcean, Hetzner Cloud, AWS, Azure, Google Cloud, Incus, Cloudflare, Infisical, Tailscale, Vercel, Neon, Supabase, Upstash, GitHub, Stripe, Resend, Amazon SES, Twilio. Partly: Backblaze B2, Doppler, 1Password, Fly.io, Postmark, APNs and FCM, Sentry, Grafana Cloud. None: Better Stack.

### [07.3]-[WHERE_THEY_DIFFER]

- Better Stack: route A full through 2 vendor providers, route B none
- Twilio and Stripe: route A a pilot left in 2024 and a pre-1.0 provider with no license, route B the description every vendor SDK comes from
- Resend, Upstash, Supabase: route A community or small providers, route B vendor descriptions
- Doppler, Sentry, Grafana Cloud: route A full providers, route B a description missing part of the surface:
  - Doppler: no file
  - Sentry: public endpoints
  - Grafana Cloud: approved endpoints
- Fly.io: route A none, route B Machines alone
- Google Cloud: both full, but only route A carries the per-resource mapping Google states by hand in Magic Modules
  - Route B leaves that mapping to the engine, and its absence ended Pulumi's `google-native`

### [07.4]-[PER_VENDOR_KNOWLEDGE]

Route A carries each provider's own schema through `GetProviderSchema`, so its per-vendor knowledge is the map from Zirbana's typed values to that provider's attributes and the quirks of its plans (perpetual diffs on Cloudflare's generated resources, first-boot fields held under `ignore_changes`, 2 protocol versions). It needs the most where providers are thin or stale: Twilio, Postmark, Resend, Stripe, 1Password, and B2, whose provider embeds a Python runtime.

Route B carries every resource's lifecycle in the engine: which call creates, which reads back, which fields are server-defaulted or immutable, how a long-running change is polled, how a retry stays idempotent, and how an existing object is imported. It needs the most where the API is imperative per resource and the description says nothing of resources:
- Google Cloud:
  - 517 of 1,018 Compute methods return operations, and update masks differ per API
  - Sole generator built on discovery alone was abandoned
- AWS outside Cloud Control: 861 EC2 operations, 32 waiters, eventual consistency by documentation
  - Through Cloud Control, the knowledge falls to the schema AWS publishes
- DigitalOcean and Hetzner Cloud: changes as chains of polled actions
- Neon and Incus: operations polled before a dependent call
- Cloudflare: 2,453 paths whose generated provider still drifts, and the largest patch set any peer keeps (3,022 files)
- Azure needs the least: one ARM model, caller-named IDs, 3 long-running header models

### [07.5]-[NEITHER]

Vendors with neither a good description nor a good provider:
- Fly.io: provider archived in 2023; Machines described, organizations and networks only in GraphQL Fly calls internal
- APNs: no description and no provider; its key is made by a person in Apple's developer account
- Postmark: Swagger 2.0 files of unresolved upkeep, and community providers last released 2023 and 2025
- 1Password: one item resource, and Connect's 11 paths, with the service-account API undescribed
- Backblaze B2: 4 resources through an embedded Python SDK, and per-page OpenAPI with no file

## [08]-[UNRESOLVED]

- Whether Backblaze publishes its per-page OpenAPI as one file, and the date of each page
- Whether Postmark keeps `swagger/server.yml` and `account.yml` current with its API, beyond the server's Last-Modified of 2026-11-12
- What Postmark's official libraries are generated from
- Whether Upstash, Incus, Infisical, and Tailscale descriptions hold faults their issue trackers do not label
- Which Twilio APIs accept `Idempotency-Key`
- How Fly.io's `fly-go` makes its Machines client, and Neon's TypeScript SDK its client
- Eventual consistency of every vendor but AWS EC2 and Neon, which no description states
- Open pull requests of `stripe/terraform-provider-stripe`, which the search quota cut
- Protocol and framework of `edbo/postmark`, which only the OpenTofu registry lists

## [09]-[SOURCES]

Sources, each read on 2026-11-29, by location and what each holds:
- [01]: `https://api.opentofu.org/registry/docs/providers/<ns>/<name>/index.json` and `/<version>/index.json`, each provider of section 04 — Newest version and date, resource and data source pages, license
- [02]: `https://registry.terraform.io/v1/providers/<ns>/<name>` and `/<version>/download/linux/amd64` — Tier, source repository, protocols
- [03]: `https://api.github.com/repos/<owner>/<repo>`, its `contents`, `go.mod`, README, and `releases/latest` — License, archived state, framework requirements, generation statements
- [04]: `https://api.github.com/search/issues?q=repo:<repo>+is:issue+is:open` and `+is:pr+is:open` — Open issues and pull requests
- [05]: `https://crates.io/api/v1/crates/<name>` — Rust crate versions, dates, repositories
- [06]: `https://api-engineering.nyc3.digitaloceanspaces.com/spec-ci/DigitalOcean-public.v2.yaml`, `https://github.com/digitalocean/openapi`, `https://github.com/digitalocean/pydo` — DigitalOcean description, Last-Modified 2026-11-27, `pydo` generation
- [07]: `https://github.com/digitalocean/openapi/issues/1285` — 192 operations removed without deprecation
- [08]: `https://docs.hetzner.cloud/cloud.spec.json` — Hetzner description, Last-Modified 2026-11-23
- [09]: `https://apidrifter.com/changes/hetzner-cloud/` — 2026-11-24 snapshot changes
- [10]: `https://github.com/aws/api-models-aws` — 452 Smithy models, EC2 and SESv2 counts
- [11]: `https://schema.cloudformation.us-east-1.amazonaws.com/CloudformationSchema.zip` — 1,930 resource types and their handlers
- [12]: `https://github.com/awslabs/aws-sdk-rust`, `https://github.com/smithy-lang/smithy-rs` — Rust SDK generated from Smithy, release 2026-11-29
- [13]: `https://docs.aws.amazon.com/ec2/latest/devguide/eventual-consistency.html` — EC2's eventual consistency
- [14]: `https://github.com/Azure/azure-rest-api-specs`, `specification/compute/resource-manager/Microsoft.Compute/Compute/stable/2026-04-01/ComputeRP.json` — 320 service folders, Compute operation and long-running counts
- [15]: `https://learn.microsoft.com/en-us/azure/azure-resource-manager/management/async-operations` — ARM long-running operation headers
- [16]: `https://github.com/Azure/azure-sdk-for-rust` — Rust crates by service, data plane alone
- [17]: `https://www.googleapis.com/discovery/v1/apis`, `https://compute.googleapis.com/$discovery/rest?version=v1` — 528 APIs, Compute methods, `requestId`, `Operation`
- [18]: `https://github.com/googleapis/google-cloud-rust` — Generated Rust crates, release 2026-11-11
- [19]: `https://google.aip.dev/151` — Long-running operations by AIP
- [20]: `https://github.com/GoogleCloudPlatform/magic-modules`, README of `https://github.com/hashicorp/terraform-provider-google` — Provider generated by Magic Modules, product and service folder counts
- [21]: `https://github.com/pulumi/pulumi-google-native` — Archived, "unmaintained", users sent to `pulumi-gcp`
- [22]: `https://raw.githubusercontent.com/lxc/incus/main/doc/rest-api.yaml`, `https://linuxcontainers.org/incus/docs/main/rest-api/` — Incus description, background operations
- [23]: `https://github.com/cloudflare/api-schemas` — Cloudflare description and its open issues
- [24]: `https://github.com/cloudflare/terraform-provider-cloudflare`, `https://registry.terraform.io/providers/cloudflare/cloudflare/latest/docs/guides/version-5-upgrade` — Provider generated from the description, no community pull requests
- [25]: `https://github.com/cloudflare/terraform-provider-cloudflare/issues/5378`, `https://github.com/cloudflare/terraform-provider-cloudflare/issues/7397` — Perpetual diffs on generated resources
- [26]: `https://github.com/cloudflare/cloudflare-typescript`, `https://github.com/cloudflare/cloudflare-go`, `https://github.com/cloudflare/cloudflare-python`, `https://github.com/cloudflare/cloudflare-rs` — Stainless generation (`.stats.yml` in each), Rust crate a work in progress
- [27]: `https://www.backblaze.com/apidocs/introduction-to-the-b2-native-api`, `https://www.backblaze.com/apidocs/b2-upload-file` — Per-page OpenAPI of the B2 Native API
- [28]: `https://github.com/Backblaze/terraform-provider-b2` — Provider embeds the B2 Python SDK
- [29]: `https://community.doppler.com/t/rest-api-and-openapi/818` — Doppler's file generated from its documents, undocumented endpoints
- [30]: `https://github.com/distilled-mirror/spec-mirror-doppler` — No first-party Doppler file, merged snippets
- [31]: `https://github.com/DopplerHQ/node-sdk`, `.manifest.json` — liblab 1.1.43 generation on 2024-04-03
- [32]: `https://app.infisical.com/api/docs/json` — Infisical description
- [33]: `https://raw.githubusercontent.com/1Password/connect/main/docs/openapi/spec.yaml`, `https://www.1password.dev/connect/api-reference` — Connect description 1.7.1 and 1.8.1
- [34]: `https://github.com/1Password/onepassword-sdk-go`, `internal/wasm/core.wasm` — SDK over a shipped WASM core
- [35]: `https://api.tailscale.com/api/v2?outputOpenapiSchema=true` — Tailscale description
- [36]: `https://docs.machines.dev/openapi.json` — Machines description, Last-Modified 2026-11-23
- [37]: `https://docs.fly.io/machines/guides-examples/managing-machines-with-the-api` — GraphQL needed for organizations and networks, an internal interface
- [38]: `https://openapi.vercel.sh/`, `https://github.com/vercel/sdk` and its issues #299, #411, #420 — Vercel description, Speakeasy generation, schema faults
- [39]: `https://neon.tech/api_spec/release/v2.json`, `https://neon.com/docs/manage/operations`, `https://neon.com/docs/reference/typescript-sdk`, `https://github.com/kislerdm/neon-sdk-go` — Neon description, operations, generated Go SDK
- [40]: `https://api.supabase.com/api/v1-json`, `https://github.com/supabase/cli/commit/8a05105c6a784d5ac7e360590ea0c0c66f5ac1e6` — Supabase description, overrides of its generated schema
- [41]: `https://upstash.com/docs/devops/developer-api/openapi.yaml`, `https://upstash.com/.well-known/api-catalog` — Upstash description and its listing
- [42]: `https://github.com/github/rest-api-description`, `https://github.com/octokit/openapi-types.ts` — GitHub description, Schema Inaccuracy issues, generated Octokit types
- [43]: `https://github.com/stripe/openapi`, `latest/openapi.spec3.sdk.json`, `stripe-<language>` repositories, `https://github.com/arlyon/async-stripe` — Stripe description, open issues, generated SDKs and Rust crate
- [44]: `https://github.com/stripe/terraform-provider-stripe` — Provider generated by Stripe's tooling, `OPENAPI_VERSION` `v2596`, no license file
- [45]: `https://github.com/resend/resend-openapi`, `https://github.com/resend/resend-rust` — Resend description, official Rust SDK
- [46]: `https://postmarkapp.com/swagger/server.yml`, `https://postmarkapp.com/swagger/account.yml` — Postmark Swagger 2.0, Last-Modified 2026-11-12
- [47]: `models/sesv2/service/2019-09-27/sesv2-2019-09-27.json` of `https://github.com/aws/api-models-aws` — SESv2 operations
- [48]: `https://github.com/twilio/twilio-oai`, `https://github.com/twilio/terraform-provider-twilio`, `https://github.com/twilio/twilio-node` and its six sibling libraries — Twilio description, pilot provider, generated libraries
- [49]: `https://www.twilio.com/docs/api/errors/17534`, `https://www.twilio.com/docs/conversations/orchestrator/concepts/async-operations` — `Idempotency-Key` mismatch error, asynchronous operations
- [50]: `https://developer.apple.com/documentation/usernotifications/establishing-a-token-based-connection-to-apns`, `https://developer.apple.com/help/account/keys/create-a-private-key/` — APNs keys made in the developer account, team-scoped keys per environment
- [51]: `https://fcm.googleapis.com/$discovery/rest?version=v1` — FCM v1 discovery document
- [52]: `https://github.com/getsentry/sentry-api-schema` — Sentry description, archived and moved, generated TypeScript client
- [53]: `https://github.com/jianyuan/terraform-provider-sentry`, `internal/apiclient/api.yaml` — Provider's own 34-path description
- [54]: `https://raw.githubusercontent.com/grafana/grafana/main/public/openapi3.json`, `https://grafana.com/api/openapi.json`, `https://grafana.com/docs/grafana/latest/developer-resources/api-reference/cloud-api/` — Grafana stack and Cloud API descriptions, approved endpoints
- [55]: `https://github.com/grafana/grafana-openapi-client-go`, `https://github.com/grafana/grafana-com-public-clients` — Generated Go clients
- [56]: `https://betterstack.com/docs/uptime/api/getting-started-with-uptime-api/`, `https://github.com/api-evangelist/better-stack` — JSON:API in prose, third-party descriptions alone
- [57]: `https://github.com/alchemy-run/distilled` — Patch files per vendor over each description
- [58]: `https://github.com/pulumi/pulumi-aws-native`, `https://github.com/pulumi/pulumi-azure-native`, `https://github.com/Azure/azure-service-operator` — Generators over CloudFormation schemas and ARM descriptions
- [59]: `https://github.com/hashicorp/terraform-provider-awscc` — Provider generated from CloudFormation schemas over Cloud Control
