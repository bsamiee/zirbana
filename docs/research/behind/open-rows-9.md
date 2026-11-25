# [OPEN_ROWS_9]

Read at `HEAD` `a6acb52` on 2026-11-25, for rows [155], [164], [169], [174], [188], [190], [192], [196], and [201] of `STANDARD.md` section 08, and each row commits `3bcd6d6`, `f246b68`, `cca0cf5`, `8ac6833`, and `d444d62` made stale. Code and specs were read at `HEAD`, crates at their release under `~/.cargo/registry/src` and on crates.io that day, `aws-sdk-rust` and `apache/opendal-reqsign` at their default branch through the GitHub API, and `terraform-provider-cloudflare` at `v5.29.0`. Trials ran on this Mac: R2 through its S3 endpoint and Cloudflare's API with the owner's keys, SeaweedFS 4.55 by the catalog's pin, a `docker:28.0.4-dind` daemon, an Alpine 3.22 container under `strace`, and trial [01]'s Mac case in a check folder; every container and bucket was named `zirbana-trial-research-open-rows-9-*` and removed, and no image was pulled to the owner's daemon. Scripts and logs sit in `<scratchpad>/agents/research-open-rows-9/trial/`. Drafted decision rows use `[new-N]` for their index, and this file decides nothing.

## [01]-[ROWS]

| [INDEX] | [ROW] | [ANSWER]                                                                          | [SECTION] |
| :-----: | :---: | :-------------------------------------------------------------------------------- | :-------: |
|  [01]   | [169] | Trials and drafted decision: no header signer passes the bans, and none is needed |    [02]   |
|  [02]   | [155] | Run: sizes read, and the case fails at `HEAD` on its stand-in npm package         |    [03]   |
|  [03]   | [174] | Fact: neither repository of the pin holds an image, so no route can be stopped    |    [04]   |
|  [04]   | [188] | Run: a trace on Linux shows each sync; the pin's `base` still names Docker Hub    |    [05]   |
|  [05]   | [201] | Drafted decision: the config hash covers each upload                              |    [06]   |
|  [06]   | [164] | Fact and change: four of five clauses hold at `HEAD`, two with a change           |    [07]   |
|  [07]   | [190] | Fact: unchanged at `HEAD`, `research/behind/open-rows-8.md` section 03 stands     |    [08]   |
|  [08]   | [192] | Stale: `Replicas` and `By::Form` landed, bucket variants wait on question [07]    |    [08]   |
|  [09]   | [196] | Stale: closed by `3bcd6d6`                                                        |    [08]   |
|  [10]   | [156] | Stale in four clauses                                                             |    [08]   |
|  [11]   | [120] | Stale in one clause: a member image takes the quiet `/build` since slice S1       |    [08]   |

## [02]-[BUCKET_SIGNER]

Row [169] asked three things: whether R2 refuses a presigned `PutBucketCors` and `PutBucketLifecycleConfiguration`, which signer of an `Authorization` header passes the bans, and whether SeaweedFS takes that signer in place of a presigned URL.

### [02.1]-[CANDIDATES]

Newest releases on crates.io on 2026-11-25, each read in source:

| [INDEX] | [CRATE]        | [RELEASE]          | [BANS]                                                                                                        |
| :-----: | :------------- | :----------------- | :------------------------------------------------------------------------------------------------------------ |
|  [01]   | `rusty-s3`     | 0.12.0, 2026-11-18 | Passes; presigns alone, `canonical_request`, `string_to_sign`, and `signature` private (`src/signing/mod.rs`) |
|  [02]   | `reqsign-core` | 3.3.4, 2026-11-23  | Fails: `anyhow` non-optional (`Cargo.toml:44`), and still on `main` at 4.0.0 (`core/Cargo.toml:34`)           |
|  [03]   | `aws-sigv4`    | 1.6.6, 2026-11-17  | Fails: `time` non-optional (`Cargo.toml:150`), and still in `[dependencies]` of `aws-sdk-rust` `main`         |
|  [04]   | Others         | Stale or unrelated | `s3-signer` 0.3.2 (2023), `aws-sign-v4` 0.3.0 (2024), `s3v4` 0.3.5 (2023), `sigv4` 0.1.0 (2019)               |

- crates.io searches for `sigv4`, `signature v4`, `aws sign`, `s3`, and `presign` by recent update found no new signer; `rusty-s3` holds no issue or pull request for header signing
- `research/behind/plan-07-bucket.md` rows 12 to 18 hold the failing deny runs of every other client, which no release since changes

### [02.2]-[TRIALS]

R2, with the account's S3 key (object read and write, bucket list) and a bucket Cloudflare's API made (`both.sh`, `r2.sh`):

| [INDEX] | [REQUEST]                                   | [ANSWER]                                                                             |
| :-----: | :------------------------------------------ | :----------------------------------------------------------------------------------- |
|  [01]   | Presigned `PUT ?cors`, signed `content-md5` | 400 `InvalidArgument`, "Search param X-Amz-Algorithm is unsupported for bucket cors" |
|  [02]   | Presigned `PUT ?lifecycle`                  | 400, the same text for "bucket lifecycle"                                            |
|  [03]   | Presigned `PUT ?versioning`                 | 400, the same text for "bucket versioning"                                           |
|  [04]   | Header-signed `PUT ?cors`                   | 403 `AccessDenied`, the key's scope                                                  |
|  [05]   | Header-signed `GET ?cors`                   | 404 `NoSuchCORSConfiguration`, the call reached                                      |
|  [06]   | Presigned object `PUT`                      | 200                                                                                  |
|  [07]   | Header-signed `CreateBucket`                | 403, the key's scope                                                                 |

Cloudflare's API with the account's bearer token, the calls `cloudflare_r2_bucket_cors` and `cloudflare_r2_bucket_lifecycle` make through `R2.Buckets.CORS.Update` and `R2.Buckets.Lifecycle.Update` (`internal/services/r2_bucket_cors/resource.go:72`, `r2_bucket_lifecycle/resource.go:72` at `v5.29.0`), in `cf.sh`:
- `POST /accounts/<account>/r2/buckets` made the bucket, `PUT …/cors` and `PUT …/lifecycle` answered `success`, each `GET` read back the rule of `*` and an expiry of 30 days beside an abort of 7, and `DELETE` removed it
- No SigV4 enters any of the four

SeaweedFS 4.55 by the catalog's pin and flags (`crates/catalog/src/object_storage/seaweedfs.rs:21`), every call presigned by `rusty_s3::signing::sign` with a signed `content-md5` (`seaweed.sh`):

| [INDEX] | [CALL]                            | [WRITE] | [READ_BACK]                |
| :-----: | :-------------------------------- | :-----: | :------------------------- |
|  [01]   | `CreateBucket`                    |   200   | None                       |
|  [02]   | `PutBucketPolicy`                 |   204   | 200, policy as written     |
|  [03]   | `PutBucketCors`                   |   200   | 200, rule as written       |
|  [04]   | `PutBucketLifecycleConfiguration` |   200   | 200, both rules as written |
|  [05]   | `PutBucketVersioning`             |   200   | 200, `Enabled`             |

- A signed `content-md5` of another body was refused with 400 `MalformedXML`, and a `PutBucketCors` with no `content-md5` answered 200, so the signed digest of decision [544] is what binds a presigned URL to its body
- R2 refuses every presigned bucket configuration call at its parameters, before any key's scope is read, and serves each through Cloudflare's API with no SigV4; B2 under `research/bucket-options.md` option (a) holds `backup` alone, made through its provider; SeaweedFS takes all four presigned; so no caller of a header signer remains, and `rusty-s3` stays the one signer
- The second round ran RustFS 1.0.6 at its pin under the same signing: `CreateBucket`, policy, CORS, lifecycle, and versioning answered 200, 204, 200, 200, and 200, each read back, and a signed `content-md5` of another body answered 400 `BadDigest`, so both members of the category take one form
- The second round also set R2 CORS through Cloudflare's API with `headers: ["*"]` and read `AllowedHeaders: ["*"]` back through S3 `GetBucketCors`, half of an open question of `research/bucket-options.md` section 05

## [03]-[ENGINE_SIZE]

Row [155]. Trial [01]'s Mac case ran at `a6acb52` in a check folder, 211 s, building every platform under `dist`:

| [INDEX] | [FILE]                                             | [BYTES]    |
| :-----: | :------------------------------------------------- | :--------- |
|  [01]   | Engine, `aarch64-apple-darwin`                     | 6,836,064  |
|  [02]   | Engine, `aarch64-unknown-linux-musl`               | 7,128,992  |
|  [03]   | Engine, `x86_64-unknown-linux-musl`                | 9,313,392  |
|  [04]   | `zirbana-cli-darwin-arm64-0.0.0.tgz`               | 3,508,260  |
|  [05]   | `zirbana-cli-linux-arm64-0.0.0.tgz`                | 3,726,167  |
|  [06]   | `zirbana-cli-linux-x64-0.0.0.tgz`                  | 4,014,299  |
|  [07]   | Wheel, `macosx_11_0_arm64`, limit 100 MB           | 3,571,188  |
|  [08]   | `Zirbana.0.0.0.nupkg`, three engines, limit 250 MB | 11,318,954 |

- Each engine grew about threefold past row [155]'s 2.2 and 2.9 MB, and every packed file sits under its registry's limit
- `cargo bloat --profile dist --crates` of the macOS engine, unstripped, gives 5.2 MiB of text: `std` 878 KiB, `aws_lc_sys` 686 KiB and `rustls` 240 KiB, so TLS is about 0.9 MiB, `serde_core` and `serde_json` 520 KiB, `regex_syntax` and `regex_automata` 195 KiB under `tracing-subscriber`'s `env-filter`, and the engine's own crates about 700 KiB
- The case fails at `HEAD`: npm and pnpm answer `ERR_MODULE_NOT_FOUND` for `node_modules/zirbana/definition`, and uv and dotnet for package `zirbana`, each `emit` exiting 78, since the engine runs a TypeScript definition through the declaring package's `zirbana/definition` (`STANDARD.md` section 06 row [02]) and the case's stand-in `zirbana` package holds `bin/zirbana.js` alone (`live-tests/tests/engine_binary_arrives.rs:269-279`), while uv and dotnet projects write `backend.ts` with no Node package at all (`:303-312`)
- `dotnet-test`, which prints the version line, passed

The trial passed before on a hand-written stand-in, never on the package a registry would carry: `packages/javascript/zirbana/package.json` holds `exports` and no `bin`, `files`, or `optionalDependencies`, and the launcher exists as test material alone (`live-tests/tests/engine_binary_arrives/npm/zirbana.js`). Change: `packages/javascript/zirbana` takes `"bin": { "zirbana": "bin/zirbana.js" }`, `"files": ["bin", "dist"]`, the launcher, and `optionalDependencies` of each platform package at the workspace version, and the case builds and packs that package in place of its `json!` manifest, as its wheel already comes from `packages/python/zirbana`; the uv project writes `backend.py`, run by the wheel's own Python package, and the dotnet project takes `Prints::Version`, since no C# declaring package exists.

## [04]-[IMAGE_ROUTES]

Row [174]. `postgres.pin` names `ghcr.io/bsamiee/zirbana-postgres:19` and `docker.io/bsamiee/zirbana-postgres:19` (decision [509]), and on 2026-11-25:
- A `docker:28.0.4-dind` daemon's pull of the arm64 manifest digest answered `denied` from GHCR and `pull access denied … repository does not exist` from Docker Hub
- GHCR refused an anonymous pull token, `gh api /user/packages/container/zirbana-postgres` answered 404, and Docker Hub's repository API answered `object not found`

Facts that follow:
- No route of decision [482] reaches an image today, so every computer builds the member image, as `research/phase-06-plan.md` gap [20] picks until the owner's first push
- A route stopped mid-pull, the native amd64 run, and the index with its attestations each wait on that push, and the row's `[ANSWERED_AT]`, "with the later day's run before S1", is past: S1 landed and the second day ran

## [05]-[STORE_SYNCS]

Row [188]. `updated` of `crates/store/src/file.rs:41-64`, called twice under `strace` on Alpine 3.22 in the Colima guest, from a musl build of an example over the store crate, its folder `/work/engine` absent:

| [INDEX] | [WRITE] | [CALLS_IN_ORDER]                                                                                                                                         |
| :-----: | :------ | :------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | First   | `mkdirat` of `engine` and `store`; `fsync` of `/work/engine` and `/work`; `flock`; staged file `fsync`; `renameat` onto `trial.json`; `fsync` of `store` |
|  [02]   | Second  | `mkdirat` `EEXIST`; `flock`; read; staged file `fsync`; `renameat`; `fsync` of `store`                                                                   |

- Each sync the doc comment names is made, and each folder's entry is synced in its parent once, on the write that made it
- What only a crash shows stays LazyFS's case; the trace is a case of `live-tests` once the store's Linux tests run in a guest
- `postgres.pin`'s repositories left Docker Hub's first place with slice S1 (`f246b68`), and its `base`, `postgres:19@sha256:aaa10f7b…`, still names Docker Hub: the quiet `/build` pulls it before each build (`crates/drivers/src/docker.rs:294-296`), and section 04 makes every computer build, so every first `up` pulls from Docker Hub, which decision [524] refuses
- The second round read that digest at `public.ecr.aws/docker/library/postgres`, `mirror.gcr.io/library/postgres`, and Docker Hub alike by `regctl image digest`, so the change is `"base": "public.ecr.aws/docker/library/postgres:19@sha256:aaa10f7ba7328b4a221a6c3184d83eef885bd16bf1f6de864757863156b0a4d1"`, ECR Public being the first registry decision [524] names that publishes it
- The bump of decision [524] and RustFS's form stay

## [06]-[UPLOAD_HASH]

Row [201]. `config_hash` reads the cleared create body alone (`crates/planner/src/docker.rs:341-344`), and the label is written from it at `:243`, while a part's `uploads` (`Upload { path, uid, gid, bytes }`, `crates/catalog/src/lib.rs:271-276`) join `Wanted` beside it at `:291`, so a catalog that writes another `pgbouncer.ini` plans no change for a running pooler. Decision [452] already recreates a container with its files before the old one stops, so a hash that covers the uploads closes the row with no new step. `config_hash` takes the uploads where `wanted` writes the label (`:243`, `:252`), so `part` passes them in before that call in place of adding them after it at `:291`. Each upload is a function of the record, a plain `userlist.txt` and an unsalted SHA-256 ACL (`crates/catalog/src/postgres.rs:113`, `valkey.rs:34`), so the hash recreates no container on a plan that changed nothing. A reload in place, `SIGHUP` for PgBouncer and `ACL LOAD` for Valkey, is a second path per member for development parts a recreate already serves. The Lima clause stays with trial [36].

## [07]-[DOCKER_PLAN_AND_BINARY]

Row [164], each clause at `HEAD`:

| [INDEX] | [CLAUSE]                      | [AT_HEAD]                                                                                                                 |
| :-----: | :---------------------------- | :------------------------------------------------------------------------------------------------------------------------ |
|  [01]   | Image removed though held     | Holds: `remove_image(OUTDATED, force)` runs on every path (`live-tests/tests/docker_answers_at_the_named_version.rs:189`) |
|  [02]   | `attach` and `served` length  | Holds: 81 and 103 lines (`crates/cli/src/commands/session.rs:245`, `:136`)                                                |
|  [03]   | `-v` and `-q` lost under `sg` | Holds: `docker` writes `arguments` then `--home` and `--path` (`crates/cli/src/commands/plan.rs:118-120`)                 |
|  [04]   | No create warning drawn       | Holds: `warned` logs each at warn (`crates/drivers/src/docker.rs:212-215`) and no case draws one                          |
|  [05]   | Three breaks uncaught         | Named by the tests' audit behind `65da6eb`, whose breaks no file at `HEAD` holds, so the row names that audit as source   |

Changes:
- `docker` of `plan.rs` reruns `env::args_os().skip(1)` and takes no `arguments`, appending nothing, so every flag a person wrote, `-v`, `-q`, `--json`, `--parallel`, `--home`, and `--path`, reaches the second run unchanged, and each caller's hand-written list leaves; `sg docker -c` keeps the environment (`PATH` and a set variable read back on Debian trixie by the second round), so an unwritten `--home` resolves alike, and an appended one would make clap refuse a flag the person already wrote
- The case inspects `OUTDATED` before its pull and removes the image only where that inspect answered 404

## [08]-[STALE_ROWS]

- Row [190]: `Stated` at `crates/document/src/app.rs:151-156` still reads `null` as absent, and `$defs.Queue` of `zirbana.schema.json` still holds no `minProperties` and `name` of `["string", "null"]`; the change of `research/behind/open-rows-8.md` section 03 applies as written
- Row [192]: `Field::Replicas` (`crates/types/src/refusal.rs:164`) and `By::Form(Form)` (`d444d62`, decision [543]) landed; what stays is `Field` variants for bucket options, which `research/bucket-options.md` [new-5] removes and question [07] of `research/behind/open-questions.md` settles
- Row [196]: `3bcd6d6` closes it in its message, with `reference_in_a_union_takes_the_thing_and_prints_its_identity_beside_other_values_printed_whole`, `reference_to_a_thing_whose_builder_tags_it_prints_the_identity_under_its_tag`, and `every_key_stays_the_key_of_its_record_whether_or_not_python_spells_it_as_a_name` in `crates/codegen/tests/builders.rs`; its last clause is no fault, since the runner prints through the same `_kernel.stated` (`packages/python/zirbana/python/zirbana/definition.py:39`)
- Row [156]: `exactOptionalPropertyTypes` is on in both `tsconfig.json` files and passes, `noUncheckedIndexedAccess` passes `tsc -p packages/javascript/zirbana`, projection steps are decision [547]'s kernel calls, and `description.rs` is 231 lines beside `description/read.rs` at 418; `isolatedDeclarations` still fails, TS9016 seven times in the vendor modules and TS9010 at `packages/javascript/zirbana/src/kernel.ts:6`
- Row [120]: the member image builds through the quiet `/build` with the `moby` exporter's options since slice S1 (`crates/drivers/src/docker.rs:120-126`), so the row's open choice is an app's build alone
- `STANDARD.md` ledger row [24], "decision [464]'s calls on R2 need a header-signed request `rusty-s3` does not make (trial [04], open row [169])", and row [44] take section 02's fact

## [09]-[CONTRADICTED]

- `DESIGN.md` decision [464], "each signed in an `Authorization` header where the vendor refuses a presigned bucket call, as R2 does": R2 serves its bucket calls through Cloudflare's API, and no header signer passes the bans
- `STANDARD.md` ledger row [24]: no call of the engine needs a header-signed request
- `DESIGN.md` decision [524]: the pin's `base` names Docker Hub, which every computer's build pulls
- `STANDARD.md` row [155]: each engine is 6.8 to 9.3 MB, and trial [01]'s case fails at `HEAD`
- `STANDARD.md` rows [156], [188], [192], [196], [120], and [174] as section 08 states

## [10]-[UNVERIFIED]

- Unverified: an R2 S3 key of Admin Read & Write scope taking a header-signed `PutBucketCors`, which one such key settles, and which no call of the engine needs under [new-1]
- Unverified: a route stopped mid-pull, which one cut pull from GHCR then a pull from Docker Hub settles once the owner's first push of gap [20] is made
- Unverified: B2's answer to a presigned bucket write, which no form needs under option (a)
- Unverified: whether a `base` named at ECR Public leaves each platform's manifest digest of `postgres.pin` unchanged, which one quiet `/build` with the new `BASE` compared against the pin settles

## [11]-[DRAFTED_DECISIONS]

Rows in the form of `DESIGN.md` section 16, each naming what it replaces or amends:

> | [new-1] | Every call of the engine on a self-hosted object storage member, its bucket options of decision [464] among them, is presigned by `rusty-s3`'s `signing::sign` with a signed `content-md5` of its body and read back presigned, and no `Authorization` header is signed, so no second signer enters; hosted forms take their options through their OpenTofu resources under `research/bucket-options.md` [new-5]; amends decisions [464] and [544] | R2 answered 400 `InvalidArgument` to presigned `PUT ?cors`, `?lifecycle`, and `?versioning` at their parameters, and Cloudflare's API, which `cloudflare_r2_bucket_cors` and `cloudflare_r2_bucket_lifecycle` call, set and read back both with a bearer token; SeaweedFS 4.55 and RustFS 1.0.6 took all five calls presigned, read each back, and refused a `content-md5` of another body; `reqsign-core` 3.3.4 needs `anyhow` and `aws-sigv4` 1.6.6 `time`, both still on their default branches (trials and sources, open row [169], 2026-11-25) |

> | [new-2] | The config hash is SHA-256 over the RFC 8785 bytes of `{ "body": <cleared create body>, "uploads": [...] }`, each upload `{ "path", "uid", "gid", "sha256" }` in path order with the hex SHA-256 of its bytes, so a changed uploaded file recreates its container under decision [452]; amends decision [214] | `config_hash` reads the body alone (`crates/planner/src/docker.rs:341-344`) while uploads join the wanted container apart (`:291`), so a new `pgbouncer.ini` left a running pooler on its old file; one form with no case for an empty list changes every hash once, before any release, and the hand-computed hashes of `tests/src/docker.rs` and `tests/src/parts.rs` and trial [02]'s byte form change with it (open row [201], 2026-11-25) |

## [12]-[SECOND_ROUND]

One fresh reader given the draft and the purpose returned `fix`, with runs of its own on R2, RustFS 1.0.6, `sg` on Debian trixie, and both registries:
- Overturned: the pin's clause of row [188] as stale, since its `base` still names Docker Hub and every computer builds; section 05 takes the change
- Corrected: trial [01]'s change makes the real npm package carry `bin` and the launcher in place of a third copy of one manifest; the `sg` rerun appends nothing; gap [20] of `research/phase-06-plan.md` contradicts nothing, since its pick is the local build; [new-1] keeps the signing rule alone and leaves hosted forms to `research/bucket-options.md` [new-5]; [new-2] names where the uploads enter and the hashes it changes; row [164]'s breaks name their audit; row [156] is stale in four clauses
- Added: RustFS 1.0.6 under the same signing, and R2's `AllowedHeaders: ["*"]`
- Refused: `served` as 98 lines, since it runs from `crates/cli/src/commands/session.rs:136` to `:238`, 103 lines
