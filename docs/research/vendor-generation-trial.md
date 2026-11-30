# [VENDOR_GENERATION_TRIAL]

Trial of the vendor client pipeline of `foundations.md` sections [02] and [07] on 2026-11-29, before any vendor crate stands on it: Redocly CLI `bundle` with `filter-in` and `--remove-unused-components`, openapi-generator's `rust` target with `library=reqwest` and `supportAsync=true`, official `protoc` with `prost-reflect`, `aws-sdk-cloudcontrol` and `google-cloud-storage`, `cargo deny check`, and both musl links through `cargo zigbuild`. Every tool was pinned in the trial folder's own `mise.toml`, the toolchain was the repository's `nightly-2026-11-23`, the host an arm64 Mac, and the trial folder was deleted after the results below were recorded.

## [01]-[TOOLS]

Pins of the trial's `mise.toml`:

| [INDEX] | [TOOL]              | [PIN]                                                   | [NOTE]                                            |
| :-----: | :------------------ | :------------------------------------------------------ | :------------------------------------------------ |
|  [01]   | JVM                 | `java = "temurin-27.0.1.1+4"`                           | Newest Temurin                                    |
|  [02]   | `openapi-generator` | `"http:openapi-generator"` 7.28.0                       | Newest release; mise's registry holds no row      |
|  [03]   | Redocly CLI         | `"npm:@redocly/cli" = "2.84.0"` over `node = "26.13.1"` | Newest; `REDOCLY_TELEMETRY=off` set for every run |
|  [04]   | `protoc`            | `protoc = "36.2"`                                       | Official release through mise's aqua row          |
|  [05]   | `zig`               | `zig = "0.17.1"`                                        | Repository's pin                                  |
|  [06]   | `cargo-zigbuild`    | `"github:rust-cross/cargo-zigbuild" = "0.24.1"`         | Repository's pin                                  |
|  [07]   | `cargo-deny`        | `cargo-deny = "0.22.2"`                                 | Repository's pin; takes `--config` before `check` |

`openapi-generator` pins a Maven Central jar URL with `{{version}}`.

Inputs, each from its source:

| [INDEX] | [VENDOR]     | [SOURCE]                                                                                            |
| :-----: | :----------- | :-------------------------------------------------------------------------------------------------- |
|  [01]   | DigitalOcean | `api-engineering.nyc3.digitaloceanspaces.com/spec-ci/DigitalOcean-public.v2.yaml`                   |
|  [02]   | Cloudflare   | `cloudflare/api-schemas` `main` `openapi.json`, 29.9 MB                                             |
|  [03]   | Stripe       | `stripe/openapi` `master` `latest/openapi.spec3.sdk.json`                                           |
|  [04]   | Stripe       | `stripe/openapi` `master` `latest/openapi.spec3.json`                                               |
|  [05]   | Azure        | `Azure/azure-rest-api-specs` `7d33abc50a`, storage `stable/2026-09-01/openapi.json`, `common-types` |
|  [06]   | Google       | `googleapis/googleapis` `fc38bc195c`, `google/storage/v2/storage.proto` and imports                 |

Pin of each input, by SHA-256 of the bytes read or by commit:

| [INDEX] | [VENDOR]     | [PIN]                                                              |
| :-----: | :----------- | :----------------------------------------------------------------- |
|  [01]   | DigitalOcean | `41d8b073dc28b24059f2713164c6bd004964755e586eaef8c065220835196b50` |
|  [02]   | Cloudflare   | `fcf99655e1b2d0855600d6629e8cc7103554325d6a569bb9a4770fe51251e886` |
|  [03]   | Stripe       | `35d8b798ce25710b5bc28c9ae0c79558c6731026f93d6c947e75363d46bf32d2` |
|  [04]   | Stripe       | `e1fd0c9ed163b6ec53594ac30d60b251d7cef5a0ee911760bc89cdceafbe227b` |
|  [05]   | Azure        | `9b3aeac07a8682e7adc3055adbde5da2d5cfb3670891856b7733535ce4d0eef0` |
|  [06]   | Google       | Commit                                                             |

Azure's storage document is Swagger 2.0 emitted from TypeSpec into one `openapi.json`, with cross-file `$ref`s to `common-types/resource-management/v5/types.json` and `managedidentity.json`.

## [02]-[SELECTION]

Operations each resource kind needs, selected by `filter-in` on `operationId` in one `redocly.yaml` with one `apis` entry per vendor:
- Droplet: `droplets_create`, `droplets_get`, `droplets_list`, `droplets_destroy`, `dropletActions_post` (resize, rename), `dropletActions_get`, `actions_get` (poll)
- DNS record: `dns-records-for-a-zone-` `create-dns-record`, `dns-record-details`, `patch-dns-record`, `update-dns-record`, `delete-dns-record`, `list-dns-records`
- R2 bucket: `r2-create-bucket`, `r2-get-bucket`, `r2-patch-bucket`, `r2-delete-bucket`, `r2-list-buckets`, `r2-get-bucket-cors-policy`, `r2-put-bucket-cors-policy`, `r2-delete-bucket-cors-policy`
- Stripe webhook endpoint: `PostWebhookEndpoints`, `GetWebhookEndpointsWebhookEndpoint`, `PostWebhookEndpointsWebhookEndpoint`, `DeleteWebhookEndpointsWebhookEndpoint`, `GetWebhookEndpoints`
- Azure storage account: `StorageAccounts_Create` (long-running), `StorageAccounts_GetProperties`, `StorageAccounts_Update`, `StorageAccounts_Delete`, `StorageAccounts_ListByResourceGroup`, `StorageAccounts_CheckNameAvailability`

Command per vendor: `redocly bundle <vendor> --remove-unused-components -o filtered/<vendor>.json`. Results:

| [INDEX] | [VENDOR]     | [RESULT]                                     | [FIRST_RUN] | [WARM] | [OPS] | [SCHEMAS] |   [BYTES] |
| :-----: | :----------- | :------------------------------------------- | ----------: | -----: | ----: | --------: | --------: |
|  [01]   | DigitalOcean | Pass, 2,133 components removed               |     15.54 s | 0.77 s |     7 |       115 |   305,089 |
|  [02]   | Cloudflare   | Pass, 7,579 components removed               |     34.36 s | 4.82 s |    14 |       207 |   413,794 |
|  [03]   | Stripe SDK   | Fail, every form below                       |           — |      — |     — |         — |         — |
|  [04]   | Stripe       | Pass from `openapi.spec3.json`, 820 removed  |      5.28 s | 0.87 s |     5 |     1,167 | 2,157,525 |
|  [05]   | Azure        | Pass, cross-file `$ref`s inlined, 88 removed |      5.67 s | 0.44 s |     6 |       319 |   525,672 |

First runs are the first invocation after `mise install`, warm runs a later one on an idle machine. Bundles of each document repeated byte for byte.

Redocly against `openapi.spec3.sdk.json`:

| [INDEX] | [FORM]                                               | [RESULT]                                                       |  [TIME] |
| :-----: | :--------------------------------------------------- | :------------------------------------------------------------- | ------: |
|  [01]   | `filter-in`, `--remove-unused-components`            | Node heap exhausted at its default 4 GB limit                  |  20.6 s |
|  [02]   | Same, `NODE_OPTIONS=--max-old-space-size=24576`      | Heap exhausted, 12.3 GB resident, 26.0 GB peak footprint       | 307.5 s |
|  [03]   | No decorator, no pruning, JSON output                | `Detected circular reference which can't be converted to JSON` |   6.5 s |
|  [04]   | `filter-in`, YAML output                             | `Maximum call stack size exceeded`                             |   2.5 s |
|  [05]   | Every `x-stripeParam` and `x-stripeProperty` removed | Bundles                                                        |   4.0 s |

Cause: 42 `$ref`s inside `x-stripeProperty.referenced_resource` and `x-stripeParam` extensions on 16 `/v2` paths, which Redocly resolves as references, while `openapi.spec3.json` holds neither extension and 504 paths against the SDK file's 471, `/v2/core/event_destinations` included.

openapi-generator's own selection, `--openapi-normalizer 'FILTER=operationId:<five Stripe ids>,REMOVE_X_INTERNAL=true'` over the whole SDK document: 32.17 s, 1.58 GB resident, 5,363 files, and all 653 operations emitted, since the `rust` target writes operations FILTER marked `x-internal: true`. FILTER is no selection path for this target.

## [03]-[GENERATION]

Stock command per vendor:

```bash
java -jar openapi-generator-cli-7.28.0.jar generate -g rust --library reqwest -i filtered/<vendor>.json -o gen/<vendor>-client \
  --additional-properties packageName=<vendor>-client,packageVersion=0.0.0,useChrono=false,reqwestDefaultFeatures=rustls,supportAsync=true \
  --global-property apiDocs=false,modelDocs=false,apiTests=false,modelTests=false
```

`useChrono` defaults to true and writes a `chrono` row, which the bans refuse, so `useChrono=false` is required. Generated manifests name `reqwest` 0.13 with defaults off and `json`, `multipart`, `query`, `form`, with features `native-tls` and `rustls` mapped to reqwest's.

| [INDEX] | [VENDOR]     | [FILES] |  [TIME] | [APPLE_SILICON_BUILD]                                                                          |
| :-----: | :----------- | ------: | ------: | :--------------------------------------------------------------------------------------------- |
|  [01]   | DigitalOcean |     134 |  6.07 s | Compiles                                                                                       |
|  [02]   | Cloudflare   |     232 |  7.43 s | 2 errors, listed below                                                                         |
|  [03]   | Cloudflare   |     232 | 11.38 s | Compiles after a 4-operation RFC 6902 patch (`test` then `remove` of each `enum`) on 2 schemas |
|  [04]   | Stripe       |   1,402 | 16.88 s | 4 errors, listed below                                                                         |
|  [05]   | Azure        |     322 |  7.21 s | Compiles                                                                                       |

Cloudflare's 2 errors: `result: {type: object, enum: [null], nullable: true}` written as an empty enum with `Self::` default. Stripe's 4 errors: `models::models::PostWebhookEndpointsRequestDescription` and `...Metadata` on form parameters.

Times ran 2 or 3 generators at once. The `enum: [null]` form appears on 94 schemas of the whole Cloudflare document, and the `anyOf: [string, enum [""]]` form on 1,213 sites of the whole Stripe document. Cloudflare's crate also raises 8 `non_snake_case` warnings on module names such as `action_parameters__asset_`.

Templated generation adds `-t templates` and `supportMultipleResponses=true`, overriding 3 stock files:
- `reqwest/api_mod.mustache`: `ResponseContent<T>` gains `headers: reqwest::header::HeaderMap`
- `reqwest/api.mustache`: `let headers = resp.headers().clone();` before the body is read, and `headers` in both `ResponseContent` returns
- `reqwest/api.mustache`: `{{^isFormParam}}models::{{/isFormParam}}` in both parameter type lines, since a form parameter's `dataType` already holds `models::`
- `Cargo.mustache`: `version.workspace`, `edition.workspace`, `publish = false`, every dependency `{ workspace = true }`, no `[features]`

`openapi-generator batch --threads 4` over one YAML file per vendor writes all four crates in one JVM: 9.53 s the first time and 4.93 s warm, byte-identical to four single `generate` runs. The same batch inside `eclipse-temurin:27-jdk` on Linux arm64 (Temurin 27.0.1.0.2) took 30 s and wrote byte-identical trees for all four vendors.

| [INDEX] | [VENDOR]     | [APPLE_SILICON_BUILD]                 |
| :-----: | :----------- | :------------------------------------ |
|  [01]   | DigitalOcean | Compiles                              |
|  [02]   | Cloudflare   | Compiles, 8 `non_snake_case` warnings |
|  [03]   | Stripe       | 4 errors, listed below                |
|  [04]   | Azure        | Compiles                              |

Stripe's 4 errors: `PostWebhookEndpointsRequestDescription` and `...Metadata` lack `Display`, called by `param_value.to_string()` into the form map.

Stripe's request bodies state `encoding: {style: deepObject, explode: true}` for `description`, `enabled_events`, `expand`, and `metadata`, and the stock form branch writes each value through `to_string()` and joins arrays with `,`, so `enabled_events` would leave as `a,b` where Stripe reads `enabled_events[]`. `SIMPLIFY_ANYOF_STRING_AND_ENUM_STRING=true` turns `description` into `Option<&str>` and leaves `metadata` (`anyOf: [object, enum [""]]`) composed.

Supporting files the generator writes beside each crate: `.gitignore`, `.openapi-generator-ignore`, `.travis.yml`, `README.md`, `git_push.sh`, and `.openapi-generator/FILES` and `VERSION`.

## [04]-[LIFECYCLE_DATA]

What each generated call returns to the lifecycle code:
- Success status:
  - Stock: dropped, `Result<models::StorageAccount, _>` returns the decoded body
  - Templated: kept in `ResponseContent::status`
- Success headers:
  - Stock: dropped, `Location`, `Retry-After`, `Azure-AsyncOperation` unreadable
  - Templated: kept in `ResponseContent::headers`
- Empty 2xx body:
  - Stock: Azure create's 202 with no body fails `serde_json::from_str("")`, a success returned as `Error::Serde`
  - Templated: `entity: None` with status and headers kept
- Error status:
  - Stock: kept in `ResponseContent::status`
  - Templated: kept
- Error headers:
  - Stock: dropped, a 429's `Retry-After` unreadable
  - Templated: kept
- Typed error:
  - Stock: `#[serde(untagged)]` enum per operation: `Status<code>` variants the spec lists, `DefaultResponse`, `UnknownValue`
  - Templated: same
- Typed success:
  - Stock: one type
  - Templated: `#[serde(untagged)]` enum of `Status<code>` variants, `Status202()` for an empty body
- Pagination:
  - Stock: decoded fields alone, DigitalOcean `links`, Cloudflare `result_info.cursor`, Stripe `has_more`, Azure `next_link`
  - Templated: same
- Retries, waits, polls:
  - Stock: none
  - Templated: none

Untagged enums pick the first variant whose shape matches the body, never the status, so an error body with all-optional fields decodes as the first error variant whatever the status. DigitalOcean's droplet and action `id` are `type: integer` with no `format`, written as `i32`.

## [05]-[OFFICIAL_SDKS]

Consumer crate `trial`, edition 2024, calling each client once so every crate links:

| [INDEX] | [CRATE]                | [ROW]                                                                                                        |
| :-----: | :--------------------- | :----------------------------------------------------------------------------------------------------------- |
|  [01]   | `aws-config`           | 1.13.4, defaults off, `behavior-version-latest`, `default-https-client`, `rt-tokio`                          |
|  [02]   | `aws-sdk-cloudcontrol` | 1.124.0, same features                                                                                       |
|  [03]   | `google-cloud-storage` | 1.22.0, defaults off, `default-rustls-provider`                                                              |
|  [04]   | `prost-reflect`        | 0.16.5, defaults off, in a second binary `reflect`                                                           |
|  [05]   | `reqwest`              | 0.13.5, defaults off, `form`, `json`, `multipart`, `query`, `rustls`, as the generated crates' workspace row |

Builds of the templated workspace (DigitalOcean, Cloudflare, Azure, `reflect`, `trial`; Stripe left out for its errors), each after the previous one:

| [INDEX] | [COMMAND]                                                        | [RESULT]                 | [TIME] |
| :-----: | :--------------------------------------------------------------- | :----------------------- | -----: |
|  [01]   | `cargo build --workspace --target aarch64-apple-darwin`          | Pass, Mach-O arm64       |   53 s |
|  [02]   | `cargo zigbuild --workspace --target x86_64-unknown-linux-musl`  | Pass, static ELF x86-64  |  114 s |
|  [03]   | `cargo zigbuild --workspace --target aarch64-unknown-linux-musl` | Pass, static ELF aarch64 |   73 s |

Earlier Apple silicon builds of the stock workspace took 75 s to 537 s of wall time while other builds shared the machine. Consumer builds read the generated Rust alone and start no JVM, Node, or `protoc`.

TLS and HTTP of the resolved graph on all 3 targets: `rustls` 0.23.46 with `aws-lc-rs`, `prefer-post-quantum`, and `tls12` on; no `ring`, `openssl-sys`, or `native-tls`; `reqwest` verifies through `rustls-platform-verifier` 0.7.1; `hyper` 1.13.0 stays beneath `reqwest`, `aws-smithy-http-client`, `hyper-rustls`, and `tonic` (under `google-cloud-gax-internal`).

Descriptors: `protoc --include_imports -I googleapis -o storage.binpb google/storage/v2/storage.proto` took 0.22 s for 384,288 bytes. `reflect` decoded it with `DescriptorPool::decode` and printed `google.api.resource` of `google.storage.v2.Bucket` (`storage.googleapis.com/Bucket`, `projects/{project}/buckets/{bucket}`) and `google.api.field_behavior` per field (`name IDENTIFIER`, `bucket_id OUTPUT_ONLY`, `project IMMUTABLE`, `location IMMUTABLE`, `storage_class OPTIONAL`); `miette` is absent from the graph.

## [06]-[DENY]

Rules copied from `.cargo/deny.toml` with the `[DIRECTIONS]` rows and the `skip` rows removed, since they name Zirbana's crates and graph: `ledger` keeps every other row, `settled` drops the `reqwest` ban as `foundations.md` [07.4] states, and `rows` adds what the graph needs. Command: `cargo deny --manifest-path Cargo.toml --workspace --config deny/<rules>.toml check`, 1.9 s to 4.1 s.

Stock generated crates, under `ledger`:
1. `banned`: `reqwest = 0.13.5` (`hyper is the one HTTP client`), `time = 0.3.55` (`jiff holds time`)
2. `rejected` license: `Unlicense` of `stripe-client` and `azure-storage-client`, the template's default
3. `parse-error` license: `Apache 2.0` of `digitalocean-client`, copied from the spec's `info.license.name`
4. `workspace-duplicate`: `url`, `serde`, `serde_json`, `serde_repr`, `serde_with`, `reqwest`, `percent-encoding` named 3 or 4 times with no workspace row
5. `default-feature-enabled`: all four clients, from `default = ["rustls"]`
6. `duplicate`: `syn`, `base64`, `rand`, `rand_core`, `getrandom`

Under `settled` the `reqwest` finding leaves and the rest stay. The templated crates clear findings 2 to 5, and `rows` passes (`advisories ok, bans ok, licenses ok, sources ok`) with these additions, each beside its source:
- `time` with `wrappers = ["aws-config", "aws-sigv4", "aws-smithy-types", "google-cloud-auth", "google-cloud-wkt"]` — each direct dependent, on all 3 targets
- `skip` `syn@2` — `aws-smithy-runtime-api-macros`, `prost-derive`, `tracing-attributes`
- `skip` `base64@0.22` — `tonic` 0.14.9, beside the 0.23 of `reqwest`, `hyper-util`, `serde_with`, `google-cloud-*`
- `skip` `rand@0.9`, `rand_core@0.9`, `getrandom@0.3` — `opentelemetry_sdk` 0.33.1 under `google-cloud-gax-internal`

Warnings left are rows the trial graph never meets: 4 `license-not-encountered`, 2 `unmatched-source` (`sqlx`, `rage`), and the `basic-toml` advisory. `jiff` 0.2 and `md5` 0.8.1 enter once each through `google-cloud-*`, with no second version in this graph.

## [07]-[GATE_COST]

Regenerate-and-compare over the four warm inputs, on an idle machine:

| [INDEX] | [STEP]                                    |  [TIME] |
| :-----: | :---------------------------------------- | ------: |
|  [01]   | Four `redocly bundle` runs, one at a time |  6.90 s |
|  [02]   | One `openapi-generator batch --threads 4` |  4.93 s |
|  [03]   | `diff -rq` against the written crates     |  0.39 s |
|  [04]   | Whole check                               | 12.90 s |

Cloudflare's patch over the 29.9 MB source took 2.09 s with `jq`. First runs after `mise install` took 15.5 s and 34.4 s for single DigitalOcean and Cloudflare bundles. Redocly's resident memory ran 230 MB to 860 MB and the generator's 245 MB to 300 MB per vendor.

## [08]-[VERDICT]

Per vendor:

| [INDEX] | [VENDOR]                  | [VERDICT] |
| :-----: | :------------------------ | :-------- |
|  [01]   | DigitalOcean              | Pass      |
|  [02]   | Cloudflare                | Pass      |
|  [03]   | Stripe                    | Fail      |
|  [04]   | Azure ARM                 | Pass      |
|  [05]   | `aws-sdk-cloudcontrol`    | Pass      |
|  [06]   | `google-cloud-storage`    | Pass      |
|  [07]   | `protoc`, `prost-reflect` | Pass      |

Reason for each verdict:
- DigitalOcean: bundles, generates, compiles, links on both musl targets; ids are `i32`
- Cloudflare: after a patch removing `enum: [null]` on 2 selected schemas
- Stripe: SDK document breaks Redocly; from `openapi.spec3.json` the client fails to compile and encodes forms against `deepObject`
- Azure ARM: cross-file `$ref`s inline, compiles; the long-running create needs the header template to read its 202
- `aws-sdk-cloudcontrol`: compiles and links on all 3 targets with a `time` wrapper row
- `google-cloud-storage`: same, with `time` wrapper rows and the `base64`, `rand`, `syn` skips
- `protoc`, `prost-reflect`: field behavior and resource annotations read with defaults off, no `miette`

Changes the pipeline of `foundations.md` [02.2] needs:
- Stripe pins `openapi.spec3.json`, since Redocly cannot bundle `openapi.spec3.sdk.json`, and that file holds every path the SDK file holds
- Stripe's form branch of `api.mustache` encodes each property by its `encoding` object (`deepObject`, `explode`) through a form encoder row, dropping `to_string()`
- Selection is Redocly `filter-in` alone, since the generator's `FILTER` leaves every operation in the `rust` target
- Templates set `supportMultipleResponses=true`, add `headers` to `ResponseContent`, guard the `models::` prefix with `isFormParam`, and decode the success and error body by `status.as_u16()` in place of `#[serde(untagged)]` shape matching
- `Cargo.mustache` writes workspace rows, `publish = false`, and no `license` or `[features]`; `useChrono=false` is a fixed option, and `reqwestDefaultFeatures` goes, since the workspace row chooses TLS
- `.openapi-generator-ignore` written by `xtask` drops `README.md`, `git_push.sh`, `.travis.yml`, and `.gitignore`
- Patches carry Cloudflare's `enum: [null]` removals and DigitalOcean's integer ids as `format: int64`, each opening with `test`
- `cargo xtask write` runs one `openapi-generator batch` over every vendor in one JVM, which keeps the check near 13 s warm for four vendors
- `deny.toml` drops the `reqwest` ban and gains the `time` wrappers above, `google-cloud-wkt` among them and no `azure_identity` until a graph holds it, and the `syn@2`, `rand@0.9`, `rand_core@0.9`, and `getrandom@0.3` skips
- `base64@0.23` leaves the skip list for a `base64@0.22` skip, since the SDKs and `reqwest` hold 0.23 and `tonic` and `bollard` hold 0.22
- `Cargo.toml`'s `hyper-rustls` row states TLS 1.3 alone, and the resolved `rustls` of the SDK graph has `tls12` on
- Generated crates take no `[lints] workspace = true`, since Cloudflare's module names fail `non_snake_case` and the workspace denies every group

Not tried: a live call to any vendor, Redocly on Linux, Kubernetes, `resend-rs`, `aws-sdk-s3`, and `azure_identity`, whose graphs add the `tower-http` 0.7 and `kube-client` rows `foundations.md` [02.2] predicts.
