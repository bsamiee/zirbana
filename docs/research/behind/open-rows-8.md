# [OPEN_ROWS_8]

Read at `HEAD` `cfe6a82` on 2026-11-24, for rows [182], [191], [192], [189], [190], [171], and [173] of `STANDARD.md` section 08, then rows [169] and [185], the two others no owner or later trial must settle. Code and specs were read at `HEAD`, crates at their pinned release under `~/.cargo/registry/src`, Backblaze's and Cloudflare's pages on that day through Exa, and `bollard` `master` at `b12ebd0` and SeaweedFS at `4.55` through the GitHub API. Trials ran on this Mac: two `docker:29.10.1-dind` containers named `zirbana-trial-open-rows-8-store-*`, one per image store, removed with their volumes, and a scratch crate under empty Cargo homes with cargo 1.102.0-nightly (`ae8f06eb4`, 2026-11-21) and cargo 1.100.0 (`3acc79c0c`, 2026-11-05). Drafted decision rows use `[new-N]` for their index, and this file decides nothing.

## [01]-[ROWS]

| [INDEX] | [ROW] | [ANSWER]                                                                        | [SECTION] |
| :-----: | :---: | :------------------------------------------------------------------------------ | :-------: |
|  [01]   | [189] | Drafted decision: a stream is a record, as `bucket` is                          |   [02]    |
|  [02]   | [190] | Fact and test rows: decoder and description differ on `null` and an empty queue |   [03]    |
|  [03]   | [191] | Drafted decision: one role, `forms`, read from one exhaustive function          |   [04]    |
|  [04]   | [192] | Drafted decision: five `Field` variants, and `By::Hosted` names its form        |   [04]    |
|  [05]   | [173] | Trials and drafted decision: a create by the image id each store gives          |   [05]    |
|  [06]   | [171] | Change: one wrapper, now                                                        |   [06]    |
|  [07]   | [182] | Answered by `research/work-model.md` rows [new-1] and [new-3]                   |   [07]    |
|  [08]   | [169] | Fact and trial owed: `rusty-s3` 0.12.0 presigns, and types no bucket call       |   [08]    |
|  [09]   | [185] | Trial: Cargo downloads the building target's platform crate alone               |   [09]    |

## [02]-[STREAM_RETENTION]

Row [189]. `Request::Stream` is a unit variant (`crates/document/src/app.rs:109`), its tag refuses a map (`:269`), and `tests/fixtures/needs-full/document.json:13` writes `"events": "stream"`, while `SHAPE.md:177` writes `stream({ retention: '3d' })` and decision [470] states the field.

Forms the repository already holds for a request with fields:

| [INDEX] | [REQUEST]  | [WORD_WHEN_EMPTY] | [WHY]                                                                                                                      |
| :-----: | :--------- | :---------------- | :------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `queue`    | Yes               | One positional `name`, then options, which the generator joins with the word (`crates/codegen/src/description.rs:441-443`) |
|  [02]   | `bucket`   | No                | Options alone, so decision [525] writes `{ "bucket": { ... } }` under decision [101]                                       |
|  [03]   | `postgres` | No                | Options alone, decision [101]                                                                                              |

- `worded` of the generator joins a word with a record only where the record takes one argument, then options (`description.rs:441-443`), so a stream of options alone cannot keep its word without a change to the generator
- Decision [101] gives a variant with fields one key holding them, and `bucket` took that form under decision [525], so a stream takes it too and the generator changes nothing
- Readers of `Request::Stream`: `crates/document/src/app.rs:282`, `:350`, `crates/resolver/src/parts.rs:192`, `tests/src/apps.rs:94`, `:307`, and `:495`, which refuses `{"stream":{}}` today, `tests/src/catalog.rs:82`, `:253`, `:355`, `tests/src/placement.rs:401`, `:463`, `:479`, and `tests/fixtures/portfolio/document.json:14`
- Generated readers: `stream()` at `packages/javascript/zirbana/src/generated/zirbana.ts:899` and the `instance` typing at `packages/python/zirbana/python/zirbana/_generated/__init__.py:766`
- `retention` trims by age and bounds no size: a stream filled under `MINID ~ <now − 7 days>` refused another's sends as one with no trim did (`research/work-model.md` section 05.9 row [02]), and `MAXLEN` and `MINID` cannot share one `XADD` (same section), so decision [470]'s bound is on age alone, a stream's own instance under `research/work-model.md` [new-10] keeps a full stream from another app's, and a stream at company 01.5's rate fills its own instance within its 7 days and refuses its own app's sends

Change:

```rust
/// A stream, with how long its entries are kept.
#[derive(Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Entries {
    /// How long an entry no group acknowledged is kept: 7 days unless stated (decision 470).
    pub retention: Duration = Duration::days(const { NonZero::new(7).unwrap() }),
}
```

`Request::Stream(Entries)` takes the `bucket` arm of `entries` and leaves `word`; `tests/src/apps.rs:307` becomes `{"stream":{}}` and `{"stream":{"retention":"3d"}}`, a refused case `stream_as_a_bare_word` joins `:513`, and `needs-full` writes `"events": { "stream": {} }`, with the TypeScript and Python builders regenerated.

## [03]-[NULL_IN_A_QUEUE]

Row [190]. The document's one rule for `null` is the description's, and `Queue` breaks it twice:

| [INDEX] | [FIELD]                 | [DESCRIPTION_ADMITS_NULL] | [DECODER_AT_HEAD]                 | [FAULT] |
| :-----: | :---------------------- | :------------------------ | :-------------------------------- | :------ |
|  [01]   | `queue.name`            | Yes, `["string", "null"]` | Absent, refused where alone       | Yes     |
|  [02]   | `queue.retention`       | No, `$ref` of `Duration`  | Absent, then 7 days               | Yes     |
|  [03]   | `keep.ready.http`       | No, required in its form  | Refused at its path               | None    |
|  [04]   | `bucket.cors`, `expire` | Yes                       | Absent                            | None    |
|  [05]   | `bucket.versions`       | No                        | Refused (`tests/src/apps.rs:517`) | None    |

- Schemars writes every `Option` field with a `null` type (`zirbana.schema.json`, `$defs.Queue.properties.name`), the generators drop that `null` (`description.rs:227`) and read optionality from `required` (`:244`), and `tests/src/vendors.rs:210` states "`null` passes any field typed `Option`"
- Descriptions admit `{"queue":{}}` and `{"queue":{"name":null}}`, holding no `minProperties`, while `Stated { name: None, retention: None }` refuses both at `queue` (`app.rs:163`)
- Builders never write `null`: TypeScript drops `undefined` in `JSON.stringify`, and Python's `stated` leaves out each `None` (`packages/python/zirbana/python/zirbana/_kernel.py:94-97`)
- `Probe` refuses `null` because its three keys are required each in its own form of `Ready`, so the description refuses them too
- `Stated` of `Queue` holds `retention: Option<Duration>` (`app.rs:155`), so `{"queue":{"name":"uploads","retention":null}}` decodes to 7 days where the description refuses it

Change, both fields refusing `null` at their path as `Probe` does (`crates/types/src/keep.rs:104-109`):

```rust
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Stated {
    #[serde(deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize")]
    name: Option<Name>,
    #[serde(deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize")]
    retention: Option<Duration>,
}
```

`Queue` takes `#[schemars(extend("minProperties" = 1))]` and its `name` `#[schemars(with = "String")]`, so the description refuses what the decoder refuses, and refused cases `name_of_null`, `retention_of_null`, and the existing `queue_holding_neither_name_nor_retention` stand at `tests/src/apps.rs:523-526`.

## [04]-[FORMS_HOLDING_AN_OPTION]

Rows [191] and [192], with decisions [193], [464], and [531].

### [04.1]-[CALLS_PER_FORM]

What each object storage form holds of decision [464]'s four options, read 2026-11-24:

| [INDEX] | [OPTION]   | [SEAWEEDFS]           | [BACKBLAZE_B2]                                                                                         | [CLOUDFLARE_R2]                                                         |
| :-----: | :--------- | :-------------------- | :----------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------- |
|  [01]   | `public`   | `PutBucketPolicy`     | `PutBucketAcl` with `x-amz-acl: public-read`; its `PutBucketPolicy` is gated to the Enterprise console | No S3 call; a custom domain of an account zone through Cloudflare's API |
|  [02]   | `cors`     | `PutBucketCors`       | `PutBucketCors`                                                                                        | `PutBucketCors`                                                         |
|  [03]   | `expire`   | Lifecycle             | `PutBucketLifecycleConfiguration`, paired rules per prefix                                             | `PutBucketLifecycleConfiguration`                                       |
|  [04]   | `versions` | `PutBucketVersioning` | Always on: `GetBucketVersioning` answers `Enabled`                                                     | None                                                                    |

Sources, in row order:
- B2 `public`: `backblaze.com/apidocs/s3-put-bucket-acl` allows `private` and `public-read` alone; `apidocs/putbucketpolicy` reads "Early Access is gated" and "available only to customers with access to the Backblaze Enterprise Web Console", where its IAM page dates production 2026-11-05; public buckets answer no unsigned `ListObjects` (`docs/cloud-storage-s3-compatible-app-keys`), as decision [465] asks
- R2 `public`: `developers.cloudflare.com/r2/buckets/public-buckets/` exposes a bucket by a custom domain that "must have been added as a zone in the same account", or by `r2.dev` "for non-production use cases", through `POST /accounts/{account_id}/r2/buckets/{bucket_name}/domains/custom` and `PUT …/domains/managed`
- B2 `expire`: `apidocs/s3-put-lifecycle-configuration` maps `Expiration` to hide and `NoncurrentVersionExpiration` to delete, needs a versioned bucket, and needs each `Expiration` paired with an `ExpiredObjectDeleteMarker` rule of the same prefix
- B2 `versions`: `docs/cloud-storage-s3-compatible-api-bucket-versions` reads "always versioned by default", so B2 honors `versions: true` and holds no call for `false`; a `NoncurrentVersionExpiration` of 1 day keeps a replaced object's old version at most a day
- R2 rows: `research/behind/open-rows-7.md` section 02

Facts that follow:
- Decision [531]'s reason for `public` holds for R2's S3 API alone: R2 serves public reads through its own API, at a host other than its S3 endpoint
- `SHAPE.md:122` states `forms: [cloudflare.r2()]` in section 03.2 and `SHAPE.md:176` `bucket({ public: true, …, versions: true })` in section 03.3, so the two examples, joined, hold what decision [531] refuses twice
- Each refusal of decision [531] makes a consumer edit an app row to move a bucket to R2 (`research/coverage.md` section 05, self-hosted to hosted row [03]), which `BRIEF.md` decision [70] and `BRIEF.md:126` call a gap the product closes, against `BRIEF.md:110`, which refuses an option a form lacks
- `public: true` gives no public address on a self-hosted form either: `ENDPOINT` is `http://<host>:<port>` (decision [334]), on another machine its private address alone (decision [258]), so no browser reads `<ENDPOINT>/<BUCKET>/<key>`, which companies 01.1, 01.6, 01.8, and 01.9 of `research/coverage.md` need for listings, renditions, media, and product images
- B2's `GetBucketVersioning` answers `Enabled` always, so decision [464]'s read-back never converges on `versions: false`, and `expire` and `versions: false` write one lifecycle document, which each `PUT` replaces whole

### [04.2]-[ROLE]

Roles of the description are one externally tagged value under `x-zirbana` per node (`description.rs:149-162`): `builder`, `fill`, `identity`, `kind`, `key`, `attach`, `uncalled`. No option of `Objects` holds one, so a new role takes no node from another.

- Key: `forms`, the name of the environment field whose words it lists (`crates/document/src/environment.rs:50`)
- Value: each word of `Form` (`crates/document/src/account.rs:103-115`) whose form holds the option, so `["backblaze.b2"]` for `public` under section 04.1's facts as the specs stand, and `[]` for an option no vendor holds
- Every option of a category with a vendor form takes the role, so a new `Form` claims no option by silence, and every self-hosted member holds every option (`BRIEF.md` section 05)
- One source: one exhaustive `const fn holds(form: Form) -> Held` in `document`, `Held` holding one `bool` per option, feeds the `schemars(extend("x-zirbana" = { "forms": … }))` of each field, as the existing `kind` role reads `KIND`, and the resolver's refusal, so a new form or option fails to compile until it is answered and the description and the plan cannot differ
- Generated doc comments name the list after the field's own doc, which decision [464] promises

### [04.3]-[REFUSAL]

Row [192]. A refusal of decision [531] is `Unhonored { subject: Owner of the share, field, by }`. What `crates/types/src/refusal.rs` lacks:
- `Field` names no bucket option and no `replicas` (`:89-156`)
- `By::Hosted` prints "where its form is a vendor's" (`:193-194`), naming no form, where `DESIGN.md` section 05 names part, option, and form; its three readers are `keep`, `on`, and `major` of an instance (`crates/resolver/src/parts.rs:101-102`)
- `By` sits in `types`, and `Form` in `document`, which depends on `types`, so `By` can name a form only once `Form` moves into `types`, as `Keep` sits there for `document`
- Decision [527]'s refusal of `replicas` fewer than its machines needs a `By` the existing set lacks: `Several` reads "left out, where `machines` holds more than one"
- `replicas` defaults to one (`DESIGN.md:586`), so under decision [527] a second `place` row is refused until the app row states `replicas: 2`, an app row edit on growth; the uncommitted tree of 2026-11-25 does so, `process.replicas.unwrap_or(NonZero::<u16>::MIN)` then `By::Fewer` (`crates/resolver/src/processes.rs:65`, `:79`), and an unstated `replicas` taken as one per placed machine leaves only a stated count to refuse

## [05]-[IMAGE_DIGEST]

Row [173], both halves.

### [05.1]-[HASH_AND_CREATE]

Decision [482] creates each container of a member from `sha256:<platform manifest digest>`, and decision [214] hashes the image as its row writes it (`crates/planner/src/docker.rs:146`). A create named so carries one image text from either repository, so its hash agrees; the trial asked whether that create holds on every image store. Valkey 9.2.0's arm64 manifest `sha256:80767f84…184371`, pulled from GHCR inside Docker 29.10.1:

| [INDEX] | [IMAGE_STORE]                  | [IMAGE_ID]                       | [BY_MANIFEST]   | [BY_REPOSITORY] |
| :-----: | :----------------------------- | :------------------------------- | :-------------- | :-------------- |
|  [01]   | `overlay2`, snapshotter off    | `sha256:e7d1f215…` config digest | `No such image` | Created         |
|  [02]   | `io.containerd.snapshotter.v1` | Equal to the manifest digest     | Created         | Created         |

Columns `[BY_MANIFEST]` and `[BY_REPOSITORY]` are `create sha256:<manifest digest>` and `create <repository>@sha256:<manifest digest>`. The second round built an image locally in the same two daemons (`<scratchpad>/agents/open-rows-8-second/trial-build.sh`, `trial-config.sh`):

| [INDEX] | [IMAGE_STORE]                  | [BUILT_ID]                                                        | [CREATES_BY]                                                    |
| :-----: | :----------------------------- | :---------------------------------------------------------------- | :-------------------------------------------------------------- |
|  [01]   | `overlay2`                     | Config digest, no manifest, `RepoDigests` empty                   | Its id; `<repository>@<id>` went to the registry and was denied |
|  [02]   | `io.containerd.snapshotter.v1` | OCI index by default, a manifest digest with `--provenance=false` | Its id; a config digest answered `No such image`                |

- Fresh 29.x daemons choose containerd, and one that already used a graph driver keeps it (`moby daemon/image_store_choice.go:15-31`, `research/behind/docker-api-150-newest.md:160`), so a Linux computer whose Docker predates 29 refuses decision [482]'s create
- Repository names serve a pulled image alone, and a built image on a graph driver holds no manifest, so decision [482]'s check of a build against the manifest digest refuses every build there
- One name serves a pulled and a built image under both stores, `sha256:<id>`, the id being the config digest under a graph driver and the manifest digest under containerd, so a pin names both digests of each platform and the body names no repository, and decision [214] hashes it as written

### [05.2]-[EXPORTER_OPTIONS]

- `BuildImageOptions::outputs` exists under the `buildkit` feature alone (`bollard-stubs-1.53.1-rc.29.3.1/src/query_parameters.rs:2162-2163`), and that feature pulls `prost` and `bollard-buildkit-proto` (`Cargo.toml:28-33`), whose `prost-derive` pulls `anyhow`, which `deny.toml:41` refuses (`research/behind/open-rows-6.md` section 6)
- `ImageBuildOutput` holds `Tar` and `Local` alone, written as `[{"type": "tar"}]` and `[{"type": "local"}]` with no attribute (`query_parameters.rs:30-61`), unchanged on `master` `b12ebd0` and in `bollard-next-stubs` 1.53.2-rc.29.3.1, so no release types the `moby` exporter with `rewrite-timestamp`, `oci-mediatypes`, and `unpack`
- `live-tests/tests/member_image_reaches_one_digest.rs:60` already writes them as one `serde_urlencoded` pair the transport appends to the `/build` query, the form slice S1 moves into the driver

## [06]-[WORKER_WRAPPER]

Row [171]. `deny.toml:37` lists `zirbana-worker-c`, `zirbana-worker-napi`, and `zirbana-worker-py`, none of which exists, beside `zirbana-tests`, which names no worker today, so the row states `ARCHITECTURE.md` section 06.3 as a rule and no present edge (`deny.toml:8-11`). `ARCHITECTURE.md:506` has `live-tests` alone use a worker crate and `drivers`, so the row lacks the one edge the architecture names twice. The uncommitted tree of 2026-11-25 already writes the row this file drafted, with the three absent crates gone and a comment that the gate allows `unused-wrapper`:

```toml
{ crate = "zirbana-worker", wrappers = ["zirbana-tests", "zirbana-live-tests"] },
```

## [07]-[QUEUE_DATABASE]

Row [182]. `research/work-model.md`, read with its second round, answers it: each queue is a table in each database of each app naming it, a send joins the transaction of the database its connection reaches, and a queue's `URL` names its app's first PostgreSQL request in key order (its rows [new-1] and [new-3]), replacing decision [287]'s `queue` database. That file's second round overturned `research/queue-model.md`'s forwarding by logical replication and `research/behind/open-rows-7.md` [new-8]'s field beside the default, so the row leaves once `specs.md` writes those rows; nothing here repeats or contests them.

## [08]-[RUSTY_S3]

Row [169], `rusty-s3` 0.12.0 at `261b2cb` read in source:
- Actions: create, delete, and head of a bucket, `GetBucketPolicy`, object calls, multipart, and `ListObjectsV2` (`src/actions/mod.rs:8-33`); none puts a policy, CORS, a lifecycle, versioning, or an ACL
- `signing::sign` presigns any request "for actions that rusty-s3 doesn't implement" (`src/signing/mod.rs:17-61`): the query is sorted by the caller, headers lowercase and sorted, and the payload unsigned; it writes a presigned URL alone, and no `Authorization` header
- R2 presigns "a single S3 operation on a single object" by `GET`, `HEAD`, `PUT`, or `DELETE` (`developers.cloudflare.com/r2/api/s3/presigned-urls/`), and B2's IAM takes an `Authorization` header, so a bucket call of decision [464] at R2 and an IAM call at B2 can fail under a presigned URL, and row [169] stays open on that trial, a refusal reopening ledger row [24]
- `hyper` sending what `rusty-s3` signs, the row's other half, is unread here
- Service is fixed to `s3` in the credential scope and signing key (`src/signing/mod.rs:79`, `signature.rs:23`)
- SeaweedFS 4.55 verifies with the service the request's own scope names (`weed/s3api/auth_signature_v4.go:848`, `:923`), so an IAM call of decision [281] scoped `s3` verifies there
- Default features are `rustcrypto` and `full`; ledger rows [24] and [44] need a feature set read against `deny.toml` in the slice that names it

## [09]-[PLATFORM_CRATES]

Row [185]. A scratch crate depending on `itoa` for every target, `winreg` 0.55 under `cfg(windows)`, and `memfd` 0.6 under `cfg(target_os = "linux")`, each run from an empty Cargo home on this Mac, rows [01] and [02] giving the same under the stable cargo 1.100.0:

| [INDEX] | [COMMAND]                                   | [DOWNLOADED]                    |
| :-----: | :------------------------------------------ | :------------------------------ |
|  [01]   | `cargo build`                               | `itoa` alone                    |
|  [02]   | `cargo fetch --target aarch64-apple-darwin` | `itoa` alone                    |
|  [03]   | `cargo fetch`                               | All 21 packages of the lockfile |

- Lockfiles list every target's packages in each case, so a consumer's build downloads only its own platform's engine crate under decision [505]
- `cargo fetch` with no target and `cargo vendor` download every platform's crate, so a consumer vendoring the development package holds every engine binary
- Second-round runs found a plain `cargo metadata` downloading all 21 and `cargo metadata --filter-platform aarch64-apple-darwin`, `cargo tree`, and `cargo check` one, so a tool reading metadata across every target, `cargo deny` among them, fetches every engine binary, while rust-analyzer filters to the host (`rust-analyzer@9c74e78e01:crates/project-model/src/cargo_workspace.rs:688-693`)

## [10]-[OTHER_ROWS]

Every other row of section 08 waits on the owner, a trial, a run of the gate, an external project, or a slice's code:

| [INDEX] | [ROWS]                                                 | [SETTLED_BY]                    |
| :-----: | :----------------------------------------------------- | :------------------------------ |
|  [01]   | [01], [168], [177]                                     | Owner, already answered or owed |
|  [02]   | [89], [116], [119], [155], [174]                       | Trials and manual steps         |
|  [03]   | [113], [166]                                           | Rasm                            |
|  [04]   | [153], [156]                                           | Run of the gate                 |
|  [05]   | [38], [51], [123], [151], [180]                        | Their phase's code              |
|  [06]   | [161], [164], [176], [186], [188], [195], [196], [197] | Slices and rebuilds owed        |
|  [07]   | [165]                                                  | Trial on a real zone            |
|  [08]   | [120], [183]                                           | Phase [07] and S12's research   |
|  [09]   | [175], [193], [194], [198], [199], [200]               | Directing session and team      |

## [11]-[CONTRADICTED]

- `DESIGN.md` decision [482], "creates every container of the member from `sha256:<platform manifest digest>`": a daemon on a graph driver answers `No such image` (section 05.1)
- `DESIGN.md` decision [464], `public` set through `PutBucketPolicy`: B2 serves that call to Enterprise customers alone and sets `public-read` by `PutBucketAcl`
- `DESIGN.md` decision [531]'s reason for `public` under R2: R2 serves public reads by a custom domain through Cloudflare's API
- `SHAPE.md:122` with `SHAPE.md:176`: sections 03.2 and 03.3, joined, hold what decision [531] refuses
- `BRIEF.md:110` against `BRIEF.md:126`: an option a form lacks is refused, and a field refused under one `hosting` value is a gap the product closes
- `STANDARD.md` row [190]: the fault is `retention: null`, and `name: null` and `{}`, which the description admits and the decoder refuses
- `STANDARD.md` row [173]: decision [482]'s create already gives one hash from either repository, and its fault is the create and the build's check on a graph driver
- `DESIGN.md:586` and decision [527]: an unstated `replicas` is one, so a second `place` row is refused until the app row states `replicas: 2`, an app row edit on growth

## [12]-[UNVERIFIED]

- Unverified: an R2 bucket's custom domain made by API in a zone of the account and read without signing, which one call on a signed-in Cloudflare account settles
- Unverified: B2's `public-read` ACL and its `NoncurrentVersionExpiration` of 1 day on a live bucket, which one B2 bucket settles
- Unverified: presigned `PUT ?cors`, `?lifecycle`, `?versioning`, and `?policy` with a body, signed by `rusty_s3::signing::sign`, at SeaweedFS 4.55, R2, and B2, and SeaweedFS's IAM `CreateUser` presigned, which one request of each settles
- Unverified: SeaweedFS 4.55 bucket policy, CORS, lifecycle, and versioning calls as decision [464] sends them, which slice S8's live case settles
- Unverified: whether the quiet `/build` adds a provenance attestation under containerd, making its id an index, which one `/build` with no `attest` parameter settles
- Unverified: RustFS 1.0.6 serving the four options, which `rustfs/src/app/bucket_usecase` read at tag `1.0.6` settles

## [13]-[SECOND_ROUND]

One fresh reader given the draft and the purpose found eleven faults with trials of its own, and each changed this file:
- Overturned: the draft's create by `<repository>@sha256:<digest>`, since a built image on a graph driver holds no manifest and its repository name went to the registry; [new-5] creates by the id each store gives
- Overturned: `name: null` as a fault-free case, since the description admits `{"name":null}` and `{}` and the decoder refuses both
- Corrected: [new-3] kept decision [527]'s default of one, which forces an app row edit on growth; [new-2]'s list per option let a new form claim every option by silence; [new-4] missed B2's read-back and its one lifecycle document
- Widened: the owner's choice on `public`, since no self-hosted form gives a public address either, and a stream's size added as an owner's choice
- Added: R2 presigns object calls alone and B2's IAM needs a header (row [169] stays open), `cargo metadata` fetching every target, nine readers of the stream request, and the two SHAPE examples set apart
- Refused: none

## [14]-[DRAFTED_DECISIONS]

Rows in the form of `DESIGN.md` section 16, each naming what it replaces or amends:

> | [new-1] | A `stream` request is written `{ "stream": { ... } }` in a document, its `retention` 7 days where unstated, and a document that writes the word alone is refused, as decision [525] states for `bucket`; amends decision [470] | Decision [101] gives a variant that takes fields one key holding them, the generator joins a word only with a record of one argument and options (`crates/codegen/src/description.rs:441-443`), and `stream` takes options alone (open row [189], 2026-11-24) |

> | [new-2] | Each option of a category a vendor's form serves takes the role `{ "forms": [<word>, ...] }` in the description, listing each word of `forms` whose form holds it, every self-hosted member holding every option; one exhaustive `const fn holds(form: Form) -> Held` in `document`, one `bool` per option, feeds both the role and the resolver's refusal, and each generated doc comment names the list; completes decision [193] and amends decision [531] | Roles are one externally tagged value per node and no option holds one (`crates/codegen/src/description.rs:149-162`), and a list per option with silence meaning every form lets a new form claim each option unread, where an exhaustive function fails to compile until it answers (open row [191], 2026-11-24) |

> | [new-3] | `Field` holds `Public`, `Cors`, `Expire`, `Versions`, and `Replicas`; `By::Hosted` becomes `By::Form(Form)`, printing which form does not hold the field, with `Form` moved from `document` into `types`; an unstated `replicas` under `'machine'` is one per machine its `place` rows name, and a stated `replicas` fewer than those machines alone is refused, by `By::Fewer`, printing "fewer than the machines its `place` rows name", as the uncommitted tree names it; amends decisions [527] and [531] | `By` sits in `types`, which `document` depends on, `DESIGN.md` section 05 names the form in a refusal, no `By` states decision [527]'s relation (`crates/types/src/refusal.rs:89-203`), and a default of one refused a second `place` row until the app row changed (`DESIGN.md:586`) (open row [192], 2026-11-24) |

> | [new-4] | Under `backblaze.b2` a bucket's `public` is set by `PutBucketAcl` with `x-amz-acl: public-read`, `versions: true` is the bucket's own state, and `expire` and `versions: false` are one lifecycle configuration, `versions: false` a `NoncurrentVersionExpiration` of 1 day, read back by its rules with no `GetBucketVersioning`, so B2 holds all four options; amends decision [464] | B2 allows `private` and `public-read` alone and serves `PutBucketPolicy` to Enterprise customers alone, its buckets are always versioned so `GetBucketVersioning` answers `Enabled`, and each lifecycle `PUT` replaces the whole document (Backblaze's S3 pages, 2026-11-24) (open rows [191] and [192], 2026-11-24) |

> | [new-5] | Each platform of a member's pin names its manifest digest and its config digest; a pulled or built member image is checked against the manifest digest under `io.containerd.snapshotter.v1` and against the config digest under a graph driver, and its containers are created from `sha256:<that digest>`, the body naming no repository, so decision [214] hashes it as written; amends decision [482] | Docker 29.10.1 on `overlay2` gave a pulled and a built image the config digest as id, answered `No such image` to a create by manifest digest, and sent `<repository>@<id>` of a built image to the registry; under containerd the id is the manifest digest and a config digest answered `No such image`; a daemon that used a graph driver keeps it on 29 (trials, `moby daemon/image_store_choice.go:15-31`) (open row [173], 2026-11-24) |

Owner's choice on `public`, since every form lacks a public address today and the answer changes what a consumer writes and reads:
- Keep decision [531] and `public` as it stands: no self-hosted bucket is readable from a browser, and a bucket moved to R2 loses `public` by an edit of its app's row, which needs `BRIEF.md:126` and decision [70] amended
- Public buckets hold `PUBLIC_URL` in their record on every form, from a `route(zone, <bucket share>, …)` row: under SeaweedFS the machine's proxy serves the bucket's path, and under R2 the same row becomes R2's custom domain on that zone; route rows then reach a share as well as a process and a container, and a public bucket takes a route row
- `versions` under R2 stays refused under either, since R2 holds no versioning, so a bucket of `versions: true` cannot move to R2 with no row edited

Owner's choice on a stream's size, since `retention` bounds age alone and a full stream instance refuses its own app's sends:
- `retention` alone: a stream past its instance's `maxmemory` refuses its app's sends until entries age out or groups acknowledge them
- Byte bound the core enforces by `XTRIM … MAXLEN ~` after its send, one more command per send, entries dropped by size before age where the instance fills
