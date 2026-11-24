# [STORES]

An audit of the parts the repository plans to run (the PostgreSQL, Valkey, and SeaweedFS members, their extensions and companion tools, the categories the catalog names, and the hosted forms of the five vendors `crates/providers` names). Each part was checked against the newest release of every store, extension, and tool on 2026-11-24, and against what named platforms run. The governing files were read whole (`CLAUDE.md`, `docs/STANDARD.md`, `docs/BRIEF.md`), along with `docs/SHAPE.md` sections 03 to 06, `docs/DESIGN.md` sections 05 and 06 and every decision row that names a store, member, extension, or tool, and the research files `parts.md`, `postgres-19.md`, `queue-store.md`, and `queue-alternatives.md`. Only parts of the other files were read: `backend-map.md` sections 01, 06 to 09, 12, 15, 16, and 18; `builder-review.md` section 04; `worker-contract.md` sections 11, 12, and 16; and `reachability.md` by search for stores. The code was read at `HEAD` (`b9c39e9`): `crates/catalog/src` with its three pin files, `crates/resolver/src/lib.rs`, `crates/document/src/app.rs`, `crates/providers/src`, and `crates/worker/src`. Four research agents read the newest sources and wrote facts into `scratchpad/agents/behind-stores/` (`pg-extensions.md`, `valkey.md`, `object-storage.md`, `categories-and-vendors.md`), and a row below that cites one of those files names it. Trials ran on this Mac under Colima 0.10.3 with Docker Engine 29.5.2 (arm64); section 07 lists them. Every container, volume, and guest folder the trials made was removed, and the owner's Colima, Docker settings, and launchd were left as found.

Findings are ranked by mark (`fault`, `depth`, `decision`, `owner`, `refused`), then by what each removes or adds. Count: 7 fault, 4 depth, 4 decision, 5 owner, 19 refused.

## [01]-[FAULT]

### [F1] SeaweedFS stores lifecycle rules and never applies them in the form decision [265] runs

- Bears on: decision [265] (`DESIGN.md:1483`), `research/parts.md:324` ("lifecycle without transitions" under Supported), and every `bucket()` that expects expiry
- Stands: the member runs `weed server … -s3` with no admin server and no worker
- Newest source: SeaweedFS 4.55 (2026-11-23, newest; the 28 commits after it change no S3 code) stores a bucket's rules, and only a scheduled `s3_lifecycle` job applies them. The admin server schedules that job daily, and a worker runs it. `weed mini` starts both, and `weed server` starts neither, so a bucket "silently retains data past its declared expiration" (`SW:S3-Lifecycle.md:3, 140-153, 165-176`; `S:weed/command/mini.go:63, 1866, 1977-2117, 2278-2302`). A pass can also be run by hand: `weed shell` `s3.lifecycle.run-shard`
- Trial: on 4.55 under decision [265]'s flags, `PutBucketLifecycleConfiguration` with expiration, noncurrent expiration, and abort-multipart rules answered 200, and `Get` returned all three rules (section 07 [T3])
- Effect: an app's expiry rule passes planning and deletes nothing. Either the member runs the lifecycle worker (an admin process and a worker beside `weed server`, or `weed mini` with its extras turned off), or the engine runs `s3.lifecycle.run-shard` on the supervisor timer that already runs base backups (`DESIGN.md:442`), or every lifecycle request is refused by name
- Amended text of decision [265]: "…and the member applies lifecycle rules by running SeaweedFS's `s3_lifecycle` job once a day on the instance's supervisor timer, since `weed server` starts no admin server or worker"
- Source: `object-storage.md` fact 1; SeaweedFS 4.55, 2026-11-23; run on 2026-11-24

### [F2] Decision [275]'s reason for running `weed shell` is false, and the shell costs about a second per share

- Bears on: decision [275] (`DESIGN.md:1493`: "SeaweedFS's IAM goes over filer gRPC, which no crate speaks"), decision [281], and decision [291] (a fresh bucket share per test)
- Stands: each bucket share is `weed shell` run through `bollard`'s exec, as `s3.bucket.create` plus `s3.configure`
- Newest source: the S3 port serves the AWS IAM API (`CreateUser`, `CreateAccessKey`, `PutUserPolicy`, `DeleteUser`), signed with SigV4, once `-s3.iam.readOnly=false` is set (`S:weed/s3api/s3api_server.go:1324-1340`, `research/parts.md` 05.5 [12])
- Trial (section 07 [T4]):
  - Through `weed shell` exec, a create took 634, 832, and 1014 ms, and a drop took 1176 and 1017 ms
  - Through the S3 port, bucket plus user plus key plus inline policy took 27 to 31 ms, and the whole drop took 20 ms
  - The new key wrote and listed its own bucket and was refused on another bucket and on `DeleteBucket`
  - The share key was refused `CreateUser` and `PutUserPolicy` on itself, and an unknown key was refused `ListUsers`
  - With the default `readOnly`, `CreateUser` answered `AccessDenied: IAM write operations are disabled on this server`
- Effect: removes the exec stream, its output parsing, and about 1.7 s from each test's bucket fixture under decision [291]. Adds one SigV4 signer the ledger lacks, since `object_store` (row [24]) signs S3 and not IAM (Unverified line 1)
- Amended text of decision [275]: "…and SeaweedFS shares through the IAM API of its S3 port, signed by the admin key of decision [266], with `-s3.iam.readOnly=false` among the flags of decision [265]"
- Source: SeaweedFS 4.55; run on 2026-11-24

### [F3] Garage ignores conditional writes and fails the category's interface

- Bears on: decision [28] (`DESIGN.md:1246`), `DESIGN.md:342` (row [03]), the entry rule at `DESIGN.md:283` ("its category's common interface"), and ledger row [24] (`PutMode::Create` as the lock of a unit)
- Stands: Garage is a member at tag v2.5.0, "with no versioning, policies, object lock, or tagging"
- Newest source: v2.6.0 (2026-11-24), which since v2.3.0 runs one node with `garage server --single-node --default-bucket` (`G:src/garage/server.rs:246-307`). Conditional headers are read on GET and copy-source alone (`G:doc/book/reference-manual/s3-compatibility.md`)
- Trial (section 07 [T6]):
  - A second `PutObject` with `If-None-Match: *` on an existing key answered 200 and overwrote it
  - A `PutObject` with a stale `If-Match` answered 200
  - `PutBucketPolicy`, `PutBucketVersioning`, `ListObjectVersions`, `PutObjectTagging`, `PutObjectLockConfiguration`, and `GetBucketNotificationConfiguration` answered `NotImplemented`
  - A `public-read` ACL left the object unreadable without a key, so the website port is the one public path
- Effect: an app's create-once write, and any lock built on one, succeeds twice in silence. Removing Garage from the members removes a member file and its forms
- Amended text of decision [28]: "Object storage defaults to SeaweedFS, with RustFS as its other member; Garage leaves the category, since v2.6.0 ignores `If-None-Match` and `If-Match` on a write"
- Source: Garage v2.6.0, 2026-11-24; run on 2026-11-24

### [F4] The PostgreSQL pin names the bare official image, against decision [201]

- Bears on: `crates/catalog/src/postgres.pin:1`, `image` at `crates/catalog/src/lib.rs:65-72`, and decision [201] (`DESIGN.md:1419`)
- Stands: `postgres:19@sha256:e99b33203b969310f42fd7edf8b3a295ee81a9909a3e2569b3ce87f25b1f4ca0`
- Newest source:
  - Decision [201] pins this repository's own image by digest, holding pgvector, PostGIS, pg_partman 5.5.1, pgmq, PgBouncer, pgBackRest, and pgschema
  - The official image holds none of them, so a `fixture(postgres({ extensions: ['vector'] }))` from this pin fails at `CREATE EXTENSION`
  - Tag `19` moved to `sha256:aaa10f7ba7328b4a221a6c3184d83eef885bd16bf1f6de864757863156b0a4d1` at 2026-11-24 13:09 UTC (Docker Hub tag API)
- Effect: the pin is wrong for every consumer until phase [06] builds the image. Open row [135] covers `UNINSTALLABLE` and not the pin
- Amended open row [135]: "…and `postgres.pin` names the member's built image by digest from the release that first builds it, never `postgres:19`"
- Source: Docker Hub tag API, read 2026-11-24

### [F5] Four rows of `DESIGN.md` section 06.4 are stale

- Bears on: `DESIGN.md:341-343`
- Newest source:
  - RustFS is at `1.0.6` (2026-11-15), not `1.0.5`
  - Garage is at `v2.6.0` (2026-11-24), and runs one node since v2.3.0 (F3)
  - MinIO's Docker Hub `minio/minio` answers 404, and the AIStor Free agreement of 2026-11-14 forbids "a production environment of any kind"
  - The maintained MinIO fork is `pgsty/silo` `RELEASE.2026-11-12T00-00-00Z` (AGPL-3.0-or-later)
- Effect: none on code; each row is corrected where it differs
- Source: Docker Hub tag API, read 2026-11-24; `object-storage.md` facts 5 and 7

### [F6] Research rows that are false today

Each is corrected in its file by the directing session:

| [INDEX] | [ROW]                                                                | [SAYS]                                                     | [READ_ON_2026_11_24]                                                                                                                                             | [SOURCE]                                                                  |
| :-----: | :------------------------------------------------------------------- | :--------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------ |
|  [01]   | `postgres-19.md` section 06 and 07 [12]                              | pg_textsearch has no PGDG build for 19                     | `postgresql-19-pg-textsearch` 1.6.0-1.pgdg13+1 sits in trixie `main` for amd64 and arm64, so 83 names                                                            | PGDG index of 2026-11-24 16:52 UTC (`pg-extensions.md`)                   |
|  [02]   | `postgres-19.md` 07 [45]                                             | The `pgsty/vchord` fork at 1.3.0 adds pg19                 | 1.5.0 of 2026-11-24 ships `postgresql-19-vchord`; upstream moved to `supervc-stack/VectorChord`, idle since 2026-04-23                                           | `pg-extensions.md`                                                        |
|  [03]   | `postgres-19.md` 07 [25], [52], [21], [30]                           | PgDog tests 16 and 17; pg_net CI 14 to 19; Barman None; CloudNativePG default 18.7 | PgDog v0.1.66 tests 18; pg_net CI 12 to 19; Barman checks a minimum version alone and refuses no 19; CloudNativePG `main` defaults to `19.0-system-trixie` (#11936) | `pg-extensions.md`                                                        |
|  [04]   | `postgres-19.md` section 06 tools                                    | odyssey 1.5.2                                              | 1.5.3 of 2026-11-24                                                                                                                                              | `pg-extensions.md`                                                        |
|  [05]   | `parts.md` 03.4 [04] and [07]                                        | Four platforms; entry through `tini`                       | True of `valkey/valkey` alone: `valkey/valkey-bundle` ships amd64 and arm64 and runs `bundle-docker-entrypoint.sh` with no `tini`                                | `valkey-io/valkey-bundle@cad0a8622615:9.2/debian/Dockerfile:76-80`, run   |
|  [06]   | `backend-map.md` section 12 and 17                                   | Supabase `v1.26.08`, Kong as gateway                       | Self-hosted tags are separate (`self-hosted/v0.8.5`, 2026-11-23), and the gateway is Envoy v1.39.6                                                               | `supabase/supabase@master:docker/docker-compose.yml:70-72`                |
|  [07]   | `backend-map.md` section 06, 07, and 18                              | Hetzner unverified; event logs at AWS, Google, Azure; R2 Data Catalog in beta | Hetzner lists no managed database or cache; Cloudflare sells K2 (beta event stream) and resells PlanetScale Postgres 17.12 or 18.7; Basin Catalog is GA since 2026-10-01 | `categories-and-vendors.md` section 05                                    |
|  [08]   | `backend-map.md` section 16 [03], [15]                               | Coolify 4.7.5, Dokploy 0.31.1, `pg_search` 0.26.6          | 4.7.6, 0.31.4, 0.26.7                                                                                                                                            | GitHub releases; `nhost/nhost@postgres@20261118-1:…/pg_search.nix:24`     |
|  [09]   | `parts.md` 04.4                                                      | SSE is not listed, and SDKs send none unasked              | Under decision [265] a `PutObject` with `x-amz-server-side-encryption: AES256` answered `500 InternalError`, since no KEK is set (D3)                            | run                                                                       |

### [F7] Decision [64] still counts four outside tools where decision [326] counts five

- Bears on: decision [64] (`DESIGN.md:1282`) and `BRIEF.md:263`
- Stands: decision [326] amends [64] by adding pg_partman. `BRIEF.md:263` states "one tool each for queue, structure, backup, and pooling, with pg_partman beside the queue's" and agrees. Decision [64]'s row still reads "four tools elsewhere"
- Effect: a reader of row [64] alone counts four tools. The row takes "amended by decision [326]", as other amended rows do
- Source: `DESIGN.md:1282`, `:1544`

## [02]-[DEPTH]

### [P1] Neither Valkey nor SeaweedFS states a backup path, and each already holds one

- Bears on: the entry rule at `DESIGN.md:283` ("a stated backup path"), `BRIEF.md:54` ("each part arrives with … backup … set"), `DESIGN.md:272` (backup belongs to a form), and `backup` of an environment
- Stands: no decision gives either member a backup, while PostgreSQL has pgBackRest (decisions [356], `DESIGN.md:440-445`)
- Served by what is picked:
  - SeaweedFS: `weed filer.backup` follows filer metadata into a sink of `replication.toml` (S3, Backblaze, local), resumes, and keeps daily folders by `-retentionDays` (`S:weed/command/filer_backup.go:56-91`, `SW:Async-Backup.md:10-70`). It runs as a second process from the member's own image against the environment's `backup` bucket, a B2 or R2 bucket of decision [178], with no second tool
  - Valkey stream instance (AOF on, decision [264]): `BGREWRITEAOF`, then a copy of `appendonlydir` read at the manifest, or `valkey-cli --rdb <file>` from the running server (`research/parts.md` 03.3 [05], [06]). A run on the supervisor timer of `DESIGN.md:442` uploads the result
  - Valkey cache instance: holds nothing to back up, by decision [263]
- Effect: adds one backup procedure per member form, and completes the entry rule for both members
- Source: SeaweedFS 4.55; Valkey 9.2.0

### [P2] A durable key-value request is stated and has no builder

- Bears on: `DESIGN.md:353` ("Durable key-value data (sessions, locks, job state) is a separate request with backup") and `Request` at `crates/document/src/app.rs:90-108`, which holds `Postgres`, `Bucket`, `Cache`, `Stream`, and `Queue`
- Stands: no request reaches a Valkey instance without eviction. A `cache()` share sits on `allkeys-lru` with no persistence (decision [263]), so a session or a lock an app writes there is evicted, and lost at a restart
- Served by what is picked: the stream instance's settings (decision [264]: `appendonly yes`, `appendfsync everysec`, `noeviction`) are the settings a durable key-value share needs, from the same pin. Valkey 9.0 adds per-field hash TTL, and 9.1 adds `HGETDEL` and `MSETEX` (`valkey-io/valkey@9.2.0:src/commands/*.json`)
- Effect: one request kind, for example a `durable` form of `cache` or a share on the stream instance, with P1's AOF backup. It changes what a consumer writes, so its spelling goes to the owner, while the capability is stated
- Source: `valkey.md` fact 9

### [P3] SeaweedFS's metrics stay off while the brief says telemetry is set

- Bears on: `BRIEF.md:54` ("each part arrives with … telemetry set"), decision [52] (telemetry outside the first build), and decision [265]
- Stands: `-metricsPort` 0, off (`research/parts.md` 04.1 [17]). PostgreSQL has statement statistics on (decision [268]), and Valkey has `INFO`
- Served by what is picked: one flag gives a Prometheus endpoint with no second process
- Effect: one flag, and a port no route publishes. Waits on the telemetry category for a reader
- Source: SeaweedFS 4.55 `weed/command/server.go:75`

### [P4] Pub/sub between processes is already granted and goes unnamed

- Bears on: decision [279] (`resetchannels &n:*`), and the realtime category no row of `DESIGN.md` section 06.1 names
- Stands: each cache share may `PUBLISH`, `SUBSCRIBE`, and `SSUBSCRIBE` on channels under its own prefix. Sharded pub/sub and client-side caching (`CLIENT TRACKING … BCAST PREFIX`) are in Valkey 9.2.0
- Effect: nothing to build. The accessor's `PREFIX` doubles as the channel prefix, and the generated doc comment of `cache` can say so. Realtime to browsers needs a server (Supabase Realtime, Soketi) and stays a container
- Source: `valkey.md` fact 9; run [T1] (a share user's `&n:*` rule held)

## [03]-[DECISION]

### [D1] A stream has no retention, and its instance refuses every send once full

- Bears on: decision [264] (`noeviction`, `maxmemory 1gb`), decision [313] (`XADD n * …`), and `research/worker-contract.md:94` (gap [19], stream trimming)
- Stands: nothing trims a stream, so the instance fills and answers every `XADD` with `-OOM`, which a sender sees (decision [264]'s own reason)
- Newest source: Valkey 9.2.0's `XADD key MINID ~ <id>` trims by entry id, and an entry id's first part is milliseconds, so a threshold of `now − retention` keeps entries by age inside the send itself (`V:src/commands/xadd.json`). Valkey lacks Redis 8.2's `KEEPREF|DELREF|ACKED` on `XADD` and `XTRIM`, and has `XDELEX … ACKED` (9.2.0) for a removal that waits on acknowledgment (`valkey.md` fact 8)
- Effect: one argument on each send, and `retention` on `stream()` as on `queue()` (decision [340]), with no maintenance process. Trimming by `MINID` drops entries a group has not read, so a worker that lags past `retention` loses them, and the promise says so
- Amended text of decision [313]: "A send to a stream is `XADD n MINID ~ <now − retention in ms> * payload <json> headers <json>`, `retention` being a field of a stream request, 7 days where unstated"
- Source: Valkey 9.2.0

### [D2] Trial [04] meets Backblaze B2 before the store rests on a conditional write

- Bears on: ledger row [24] (`object_store`, `PutMode::Create`), trial [04] (`ARCHITECTURE.md:616`), and `store: backblaze.b2('<bucket>')` at `SHAPE.md:92`
- Stands: the lock of a unit is a create-once write to the store's bucket
- Newest source: reports say B2 answers `If-None-Match: *` with `501 NotImplemented`, and no Backblaze page states support (`object-storage.md` [b6]). R2 evaluates `If-Match` and `If-None-Match` atomically, on `CompleteMultipartUpload` too. Hetzner refuses conditional writes on a versioned bucket
- Effect: if B2 answers 501, the drawn root example cannot lock its state
- Amended text of trial [04]: "…against B2, R2, and Hetzner each, and a store whose bucket refuses `If-None-Match` is refused at planning by name"
- Source: `object-storage.md` section 7; Unverified line 2

### [D3] The SeaweedFS member answers 500 to an SSE-S3 write

- Bears on: decisions [265] and [266]
- Stands: no KEK is set
- Trial: `PutObject` with `ServerSideEncryption=AES256` answered `500 InternalError` under the member's flags. RustFS 1.0.6 refused the same write with a named `InvalidRequest`
- Newest source: `WEED_S3_SSE_KEK` or `[s3.sse]` in `security.toml` turns SSE-S3 on (`SW:Server-Side-Encryption.md:120-163`)
- Amended text of decision [266]: "…and `WEED_S3_SSE_KEK` to a generated key held beside it, so an SSE-S3 write is served"
- Source: run [T3]; `object-storage.md` fact 4

### [D4] RustFS's update check is preset off before RustFS enters

- Bears on: the RustFS member (decision [28]) and the closed-start rule decision [265] applies to SeaweedFS's telemetry
- Newest source: RustFS 1.0.6 sets `RUSTFS_CHECK_UPDATE` true by default and fetches `version.rustfs.com/latest.json` (`R:crates/config/src/constants/console.rs:110-118`, `R:rustfs/src/update.rs:101`)
- Effect: one variable in the member's container, `RUSTFS_CHECK_UPDATE=false`. SSE-S3 there needs `RUSTFS_SSE_S3_MASTER_KEY` (run [T5])
- Source: RustFS 1.0.6, 2026-11-15

## [04]-[OWNER]

### [O1] Public buckets, CORS, expiry, and versioning are what `bucket()` offers or what no app gets

- Bears on: `Request::Bucket` (`crates/document/src/app.rs:97-99`, fieldless), decisions [265] (`-s3.allowedOrigins *` server-wide) and [281] (share actions `Read,Write,List,Tagging`), `SHAPE.md` section 03.3, and decision [188] (an engine-made vendor bucket is private, with no other field)
- Trial (section 07 [T4]): a decision-[281] key was refused `PutBucketLifecycleConfiguration`, `PutBucketCors`, `PutBucketPolicy`, `PutBucketVersioning`, and a `public-read` ACL. The engine, holding the admin key, is the only party that can set any of these
- Hosted parity:

  | [FEATURE]                   | [SEAWEEDFS_4_55]                         | [RUSTFS_1_0_6] | [R2]                              | [B2]                                   | [HETZNER]                          |
  | :-------------------------- | :--------------------------------------- | :------------- | :-------------------------------- | :------------------------------------- | :--------------------------------- |
  | Public read                 | Policy `Principal: *`, ACL, `anonymous`  | Policy, ACL    | Custom domain, or `r2.dev`        | Bucket type `allPublic`                | Policy or ACL at creation          |
  | CORS                        | Yes                                      | Yes            | Yes                               | Yes                                    | Yes                                |
  | Lifecycle expiry            | Stored, applied only by the worker (F1)  | Yes            | Yes                               | Days and noncurrent, paired rules      | Yes                                |
  | Versioning                  | Yes                                      | Yes            | No                                | Always on                              | Yes                                |
  | Presigned GET, PUT, POST    | Yes (run)                                | Yes (run)      | 1 to 604800 s, not on custom domains | Yes                                    | Yes                                |

- Options:
  1. `bucket({ public, cors, expire: { prefix, after }, versions })`, each field marked by the forms that hold it, so `versions` is refused under R2
  2. No fields: the server-wide `*` CORS stays, nothing is public, nothing expires
  3. Grant `Admin:<bucket>` to the share, so app code configures its own bucket, which breaks parity with R2 (no policy API) and lets an app delete its bucket
- Take option 1 with `public` and `expire` first. `cors` follows, since a presigned upload from a browser needs it once `*` is narrowed
- Source: runs [T3] to [T5]; `object-storage.md` section 7

### [O2] Search: no category names it, and two picked parts now serve BM25

- Bears on: `DESIGN.md:221-241` (no search row), decision [364] (extensions from the image alone), decision [268] (preload list), and `BRIEF.md:7`
- Newest source:
  - Core 19 full-text search ranks without global statistics: "the ranking functions do not use any global information" (`docs/19/textsearch-controls.html`)
  - pg_textsearch 1.6.0 (2026-11-23, PostgreSQL License) adds a `bm25` index, the `<@>` operator, and `bm25query`, needs `shared_preload_libraries`, and is a PGDG package for 19 on both architectures (`timescale/pg_textsearch@v1.6.0:README.md:9-18, 90-119`)
  - valkey-search 1.3.0 (2026-11-18, BSD-3-Clause) indexes TEXT with BM25 and 12 languages, TAG, NUMERIC, and vectors, adds `FT.AGGREGATE`, `FT.HYBRID`, and `FT.CURSOR`, runs standalone, and saves indexes in RDB
  - In run [T1] on `valkey/valkey-bundle:9.2.0-trixie`, text, tag, numeric, and aggregate queries answered, the index survived a restart after `SAVE`, and a share user with `~n:*` created and searched indexes on its own prefix and was refused another prefix and another's index
  - The bundle costs 524 MB of image against 199 MB, and 45 MB of RSS idle against 12 MB. Forkless saves never run under its modules, `CLUSTER MIGRATESLOTS` is refused, and it is not a drop-in for RediSearch: Dialect 2 alone, with no `FT.ALTER`, `FT.ALIAS*`, `FT.SUG*`, or GEO field (`valkey.md` facts 2 to 5)
  - Supabase, Nhost, and Appwrite search inside PostgreSQL (`categories-and-vendors.md` section 02)
- Options:
  1. No category: an app uses core full-text search, `pg_trgm`, and `unaccent` in its own database, which works today
  2. Add `postgresql-19-pg-textsearch` to the member's image and to the preload list, so `postgres({ extensions: ['pg_textsearch'] })` gives BM25, with no new member or category
  3. Pin `valkey/valkey-bundle`, so every cache share gains `FT.*`, `JSON.*`, and `BF.*`
- Take option 2: one PGDG package and one preload, and the index stays transactional with the rows it covers. Option 3 is refused under R14
- Source: `pg-extensions.md` fact 1; runs [T1] and [T2]

### [O3] SeaweedFS stays the default only with F1 corrected

- Bears on: decision [28] and `DESIGN.md:340`
- Newest source:
  - Runs [T3] and [T5] gave SeaweedFS 4.55 and RustFS 1.0.6 the same answers on presign, policy, ACL, versioning, lifecycle storage, CORS, conditional writes, tagging, and object lock
  - RustFS also answered `PutBucketWebsite` and serves S3 notifications. SeaweedFS answered `NotImplemented` to website, and has filer webhooks in place of S3 notifications
  - SeaweedFS does not apply lifecycle under `weed server` (F1), and RustFS's enforcement in one container is Unverified line 3
  - RustFS phones home by default (D4) and has refused ACL authorization by design
- Options:
  1. Keep SeaweedFS, with F1, D3, and F2 landed
  2. Make RustFS the default and SeaweedFS the other member
- Take option 1: the decisions, trials [34], and the share procedure are written for SeaweedFS, and F1 costs one timer
- Source: runs [T3], [T5]; `object-storage.md` facts 1, 3, 6

### [O4] Email is in no category

- Bears on: `BRIEF.md:79-89` (kinds) and `backend-map.md` section 12 (bought services)
- Newest source: platforms send over SMTP a person supplies, mostly for sign-in mail (Supabase, Nhost), and only Appwrite and PocketBase send general mail. Cloudflare Email Service is in public beta and needs the domain on Cloudflare DNS, which `SHAPE.md:84` already holds as a zone. On the Free plan it sends to verified addresses alone (`categories-and-vendors.md` section 05)
- Options:
  1. Outside the catalog: SMTP credentials are `secret()` settings of an app, which works today
  2. A hosted-only `email` category with a Cloudflare form
- Take option 1 until Email Service leaves beta
- Source: `categories-and-vendors.md`

### [O5] A hosted PostgreSQL through Cloudflare means PlanetScale at major 18

- Bears on: `SHAPE.md:159-160` (`hosting: 'vendor'` resolves each category to the vendor that offers it) and `crates/providers/src/cloudflare.rs`
- Newest source:
  - Cloudflare creates PlanetScale Postgres 17.12 or 18.7 databases billed on its own invoice, and Hyperdrive pools an outside database and holds no data
  - Hetzner, Backblaze, GitHub, and Doppler sell no PostgreSQL, and no vendor of the five sells a Redis-protocol store
  - Cloudflare Queues have no dedup key, a delay of 24 hours at most, and a 12-hour visibility on pull consumers. K2 is a beta event stream with a 5-minute lease
- Options:
  1. `hosting: 'vendor'` with these five vendors refuses relational, cache, stream, and queue by name, as `SHAPE.md:160` states
  2. Add a Cloudflare-resold PlanetScale form
- Take option 1: major 18 breaks the held 19, and the form controls no extension or preload
- Source: `categories-and-vendors.md` section 04, rows on Hyperdrive, Queues, and K2

## [05]-[REFUSED]

| [INDEX] | [CONSIDERED]                                                    | [FACT_AGAINST]                                                                                                                                                                                                 | [SOURCE]                                                                     |
| :-----: | :-------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------- |
|  [R1]   | TimescaleDB                                                     | No release builds for 19: 2.32.1 refuses it (`CMakeLists.txt:387`), and `main` is 2.33.0-dev. TSL §2.1(b) and §3.10 allow shipping it only in a product "not primarily database storage or operations" whose users cannot change the schema through Timescale DDL, and §2.2 forbids a database-as-a-service | `timescale/timescaledb@2.32.1:tsl/LICENSE-TIMESCALE:62-119, 186-206`         |
|  [R2]   | ParadeDB `pg_search`                                            | No pg19 feature; PR #7653, opened 2026-11-24, adds one. `UNINSTALLABLE` stays right                                                                                                                           | `paradedb/paradedb@main:pg_search/Cargo.toml:46`                             |
|  [R3]   | pg_cron                                                         | Decisions [319] and [368] hold: the slot table and pg_partman's worker cover what pg_cron would. Supabase and Nhost run it for SQL schedules, which the worker's `schedule` source serves                    | `categories-and-vendors.md` section 02                                       |
|  [R4]   | pg_net, pgsql-http                                              | `postgresql-19-http` 1.7.2 is in PGDG, and pg_net 0.20.5 is in Pigsty alone. `SHAPE.md:525` makes a webhook app code, and an HTTP call inside a transaction holds a backend                                       | `pg-extensions.md` fact 6                                                    |
|  [R5]   | pgvectorscale, VectorChord                                      | pgvectorscale has no 19 build (pgrx 0.16). The vchord fork 1.5.0 has 19 packages under AGPL-3.0 or ELv2. pgvector 0.8.7 in the image serves `vector`                                                          | `pg-extensions.md` fact 3, F6 [02]                                           |
|  [R6]   | pgjwt, pg_session_jwt, supautils, pg_oidc_validator             | pgjwt has had no commit since 2023-03-02. pg_session_jwt has no 19 build. supautils fits Supabase's roles. pg_oidc_validator 1.1.0 states 19 and is not in PGDG. Identity is outside the first build (decision [52]) | `pg-extensions.md` fact 5                                                    |
|  [R7]   | wal2json, pglogical, Supabase Realtime, Electric                | No consumer of change capture exists in the specs. Realtime CI runs 14, 15, and 17, and Electric runs 14 to 18                                                                                                | `pg-extensions.md` fact 7                                                    |
|  [R8]   | Supavisor, PgDog, PgCat, Odyssey in place of PgBouncer          | No pooler states 19, and PgBouncer 1.26.1 ran transaction mode on 19.0 (`queue-store.md` section 10). PgCat has had no release since 2024-11-11                                                              | `pg-extensions.md` fact 8                                                    |
|  [R9]   | WAL-G, Barman in place of pgBackRest                            | Decision [356]'s trial holds, and pgBackRest `main` lists 19 as released. WAL-G added 19 on `master` alone, on 2026-11-24                                                                                     | `pg-extensions.md` fact 9                                                    |
|  [R10]  | Atlas, Sqitch, pg-schema-diff in place of pgschema              | Atlas's Apache-2.0 build lacks views, functions, triggers, sequences, partitions, RLS, and extensions, and its CI runs 10 to 15. Sqitch is imperative, with CI to 18. Decision [355]'s patched build stays, since pgschema `main` still refuses 19 (`internal/postgres/embedded.go:461`) | `pg-extensions.md` fact 10                                                   |
|  [R11]  | Redis 8.12.0                                                    | RSALv2, SSPLv1, or AGPLv3, with its four modules under the same three                                                                                                                                         | `redis/redis@8.12.0:README.md:499-503`                                       |
|  [R12]  | Dragonfly v2.1                                                  | DSAL caps production at 100 vCPUs, allows the licensor to monitor use, and bars distribution as a standalone store                                                                                            | `dragonflydb/dragonfly@v2.1:LICENSE.md:11-33`                                |
|  [R13]  | KeyDB, Garnet v2.2.14                                           | KeyDB's last release is v6.3.4 of 2023-10-30. Garnet (MIT) has no streams, `FCALL`, `WAIT`, or client tracking                                                                                               | `valkey.md` fact 10                                                          |
|  [R14]  | `valkey/valkey-bundle` as the Valkey pin                        | Forkless saves never run under its modules, `MIGRATESLOTS` is refused, the image grows from 199 to 524 MB and idle RSS from 12 to 45 MB, and it is not a drop-in for RediSearch. O2 option 2 serves search      | `valkey.md` facts 2, 3, 5; run [T1]                                          |
|  [R15]  | MinIO, `pgsty/silo`                                             | No `minio/minio` image, and AIStor Free forbids production. silo is an AGPL fork whose standing past one release is unread                                                                                     | `object-storage.md` fact 7                                                   |
|  [R16]  | Ceph RGW                                                        | No maintained single-container image: `ceph-container` is archived, and RGW on `dbstore` is "Experimental"                                                                                                    | `object-storage.md` fact 8                                                   |
|  [R17]  | A Valkey database per test in place of a prefix share           | `FLUSHDB` cleared 200,000 keys in 12 ms where `SCAN` with `UNLINK` by prefix took 1550 ms (run [T2]). An app reads `PREFIX` and its URL names database 0, so a database per test differs from the deployed share, and decision [291]'s prefix stays. A test holds few keys | run [T2]                                                                     |
|  [R18]  | `FILE_COPY` with `file_copy_method = clone` for fixture templates | Decision [289] holds: `WAL_LOG` was faster in every timed cell on the guest's ext4 (`research/parts.md` 06.3)                                                                                                | `research/parts.md` 06.3                                                     |
|  [R19]  | pg_duckdb, pg_lake inside PostgreSQL                            | DuckDB and ClickHouse hold their own categories in `DESIGN.md:229-230`                                                                                                                                         | `research/postgres-19.md` 07 [46]                                            |

## [06]-[FIXTURES]

What resets each store fast for a test, against decisions [289] to [291]:

| [INDEX] | [STORE]    | [DECIDED]                                                                 | [MEASURED]                                                                                                                   | [STANDING]                                     |
| :-----: | :--------- | :------------------------------------------------------------------------ | :--------------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------- |
|  [01]   | PostgreSQL | Template per request, `CREATE DATABASE … STRATEGY WAL_LOG`, drop `WITH (FORCE)` | 11.7 to 26.5 ms per copy, about 6 ms per drop (`research/parts.md` 06.3)                                                     | Holds; F4 must land first, since the fixture's image is the pin |
|  [02]   | Valkey     | A prefix and its user per test, dropped at scope end                      | `ACL SETUSER` per test; a drop by `SCAN` and `UNLINK` took 1550 ms for 200,000 keys; `FLUSHDB` 12 ms; `COPY … DB n` works     | Holds (R17)                                    |
|  [03]   | SeaweedFS  | A bucket and its identity per test, through `weed shell`                  | 634 to 1014 ms per create, 1017 to 1176 ms per drop; through the IAM API, 27 to 31 ms and 20 ms                              | F2                                             |
|  [04]   | Queue      | A queue and its role per test on the fixture server                       | Not timed                                                                                                                    | Unverified line 5                              |

## [07]-[TRIALS]

Each ran on 2026-11-24 on this Mac (Colima 0.10.3, 4 CPUs, 6 GiB, Docker Engine 29.5.2, arm64) in containers named `zirbana-trial-stores-*`, all removed after. The S3 probes are `uv run --script` files kept in `scratchpad/agents/behind-stores/` (`s3probe.py`, `s3share.py`, `s3time.py`, `s3iam.py`, `s3iam2.py`).

| [INDEX] | [TRIAL]                                                                                                                  | [RESULT]                                                                                                                                                                                                       |
| :-----: | :----------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [T1]   | `valkey/valkey-bundle:9.2.0-trixie` (`sha256:cc210fe6…0404`): `MODULE LIST`, `FT.CREATE` over TEXT, TAG, NUMERIC, and VECTOR, `FT.SEARCH`, `FT.AGGREGATE`, `JSON.*`, `BF.*`, restart, and a share user on `~n:*` | Modules json 1.1.0, search 1.3.0, bf 1.0.1, and ldap. Every query answered. `CF.*`, `TOPK.*`, and `CMS.*` are unknown commands. The index survived a restart after `SAVE`. The share user created and searched `n:` indexes and was refused another prefix, another's index, and `FT._LIST` |
|  [T2]   | 200,000 keys in database 6: `FLUSHDB SYNC`, then `SCAN` with `UNLINK`; `COPY … DB 3`; a user with `resetdbs db=5`         | 12 ms against 1550 ms. `COPY` worked. The `db=5` user was refused database 0 and `FLUSHDB`                                                                                                                    |
|  [T3]   | `chrislusf/seaweedfs:4.55` under decisions [265] and [266], probed by boto3                                              | Presigned GET, PUT, and POST worked. Anonymous GET answered 403, then 200 under a `Principal: *` policy, while anonymous PUT and LIST stayed 403. Versioning, three lifecycle rules stored, CORS, `If-None-Match`, `If-Match`, tagging, and object lock all worked. SSE-S3 answered 500, and website answered `NotImplemented` |
|  [T4]   | The same server: a decision-[281] share, `weed shell` timings, S3 timings, then `-s3.iam.readOnly=false` with IAM API shares | The share was refused lifecycle, CORS, policy, versioning, and a public ACL. Times are in F2 and section 06. The IAM-made key was confined to its bucket, and the share key was refused every IAM write |
|  [T5]   | `rustfs/rustfs:1.0.6`, one container, named volume, the same probe                                                       | As [T3], with website answering 200, and SSE-S3 refused with a named `InvalidRequest` asking for `RUSTFS_SSE_S3_MASTER_KEY`                                                                                   |
|  [T6]   | `dxflrs/garage:v2.6.0`, `replication_factor = 1`, layout assigned, key with `--create-bucket`                            | The probes are in F3. Lifecycle and CORS were stored, and SSE answered 200                                                                                                                                    |

## [08]-[UNVERIFIED]

- Unverified: which Rust crate signs an IAM `POST /` with SigV4 under this repository's `deny.toml` (`reqsign`, `aws-sigv4`), since `object_store` exposes no signer for other services. Settled by `cargo deny check` in a probe crate naming each, and a call of its signer against run [T4]'s server
- Unverified: Backblaze B2's answer to `If-None-Match: *` in November 2026. Settled by `aws s3api put-object --bucket <b> --key k --body f --if-none-match '*' --endpoint-url https://s3.<region>.backblazeb2.com`, run twice
- Unverified: whether RustFS 1.0.6 in one container applies an expiry rule. Settled by a rule of `Days: 1` with RustFS's own scan interval shortened, or by reading `R:crates/ecstore` for its lifecycle scanner at the tag
- Unverified: whether `weed mini` takes flags that turn off WebDAV, the admin page's sign-in, and its development SSE keys, so that `mini` could serve F1 as one process. Settled by `docker run --rm chrislusf/seaweedfs:4.55 mini -h`
- Unverified: the time of a queue fixture (`pgmq.create`, the key index, a role, and grants), then its drop, on a shared fixture server. Settled by timing decision [302]'s statements nine times on `postgres:19-trixie` with pgmq 1.13.2
- Unverified: whether PGDG now publishes `postgresql-19-partman` 5.5.1, which ends decision [318]'s build from the tag. Settled by `curl -s https://apt.postgresql.org/pub/repos/apt/dists/trixie-pgdg/main/binary-arm64/Packages.gz | gunzip | rg -A2 'Package: postgresql-19-partman'`
- Unverified: whether pg_textsearch's preload sets `BGWORKER_INTERRUPTIBLE` or connects to a database, which would block a template copy as pg_cron's launcher does (`research/parts.md` 06.2 [03]). Settled by a template copy on an image with `postgresql-19-pg-textsearch` preloaded
- Unverified: whether a SeaweedFS lifecycle pass by `weed shell` `s3.lifecycle.run-shard` covers every bucket in one call. Settled by `printf 's3.lifecycle.run-shard -h\n' | weed shell` in the member's container
- Unverified: whether Cloudflare R2 public read through a custom domain serves a bucket an engine creates by API alone, with no dashboard step. Settled by the R2 custom-domain API page and one `POST /accounts/:id/r2/buckets/:b/domains/custom`
