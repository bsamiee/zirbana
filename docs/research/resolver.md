# [RESOLVER]

Inventory of what phase [04] of `STANDARD.md` section 06 builds, the catalog and the resolver, read from the specs on 2026-11-24 before any of it is written: what a category, a member, and a form each state, the four first members and the queue on PostgreSQL, every rule the resolver applies, every refusal at planning, what the resolver returns, how peers shape the same thing, what the specs leave unstated, and where files disagree. Files read: `STANDARD.md`, `BRIEF.md`, and `SHAPE.md` whole, `DESIGN.md` sections 01 to 13 and 16, `ARCHITECTURE.md` whole, `research/shapes.md`, `research/builder-review.md`, `research/rust-architecture.md`, `research/postgres-19.md`, `research/versions.md`, `research/worker-contract.md` in part, and the sources of `crates/catalog`, `crates/resolver`, and `crates/types`. A citation is `FILE:line`, where `SHAPE`, `DESIGN`, `BRIEF`, `ARCH`, and `STANDARD` are the files of `docs`, `shapes` is `research/shapes.md` cited by section and row, and a code path is cited from the repository root. Upstream images and releases were read on 2026-11-24 from Docker Hub's tag API and GitHub's release API, and peers from their source at the tag each row names. This file records facts and decides nothing: no row fills a gap, picks a shape, or proposes a type.

## [01]-[MEMBER_INTERFACE]

### [01.1]-[LEVELS]

What a category, a member, and a form each state, and which of it `ARCHITECTURE.md` calls data the resolver reads and which a procedure (ARCH:502, 503):

| [INDEX] | [LEVEL]  | [STATES]             | [MEANING]                                                               | [KIND_STATED]                     | [SOURCE]                  |
| :-----: | :------- | :------------------- | :---------------------------------------------------------------------- | :-------------------------------- | :------------------------ |
|  [01]   | Category | Share kind           | What one app receives: a database and roles, a bucket and a key         | Unstated as data or procedure     | DESIGN:258, ARCH:499      |
|  [02]   | Category | Property vocabulary  | Outputs every member emits, each an environment variable of an app      | Unstated as data or procedure     | DESIGN:259, 207, ARCH:499 |
|  [03]   | Member   | Options              | Fields a consumer sets, each marked by the forms that support it        | Data the resolver reads           | DESIGN:260, ARCH:502, 504 |
|  [04]   | Member   | Image pin            | One pin file per member, by digest, that an updater bumps               | Data the resolver reads           | DESIGN:261, 444, ARCH:502 |
|  [05]   | Member   | Forms                | One per value that selects it: `machine`, `cluster`, or a vendor's name | Unstated as data or procedure     | DESIGN:262, ARCH:500      |
|  [06]   | Form     | Resources            | Containers, volumes, files, cluster objects, or vendor resources        | Data the resolver reads           | DESIGN:263, ARCH:502      |
|  [07]   | Form     | Readiness            | The check that says an instance serves                                  | Unstated as data or procedure     | DESIGN:264, ARCH:501      |
|  [08]   | Form     | Share procedure      | Observe, create, retire, inside a running server                        | Procedure, code against `types`   | DESIGN:265, 270, ARCH:503 |
|  [09]   | Form     | Backup and restore   | How its data is copied out and brought back                             | Procedure, code against `types`   | DESIGN:266, 246, ARCH:503 |
|  [10]   | Form     | Upgrade              | How a new release is taken, and how stored data is converted            | Procedure, code against `types`   | DESIGN:267, 448, ARCH:503 |
|  [11]   | Member   | Scheduling reach     | Which scheduling choices it has a form for, and one machine, many, both | Not in the table of DESIGN 06.2   | DESIGN:281                |
|  [12]   | Member   | Backup path          | A stated backup path, a condition of entry                              | Not in the table of DESIGN 06.2   | DESIGN:280                |
|  [13]   | Member   | Kept majors          | An image of each major of a stateful member it can upgrade from         | Not in the table of DESIGN 06.2   | DESIGN:452, 1144          |
|  [14]   | Member   | Member word          | `store` of a queue or a stream is "the member's word"                   | Not in the table of DESIGN 06.2   | DESIGN:360, SHAPE:464     |
|  [15]   | Embedded | Volume, path, backup | A volume, a path output, and a backup command, with no instance         | Stated alone for embedded members | DESIGN:272, ARCH:505      |

- Backup, restore, and upgrade belong to a form, never to a member (DESIGN:269), and decision [25] of `DESIGN.md` states that each form states its own resources and procedures against a trait drivers implement (DESIGN:1182)
- A share is no data: databases, roles, grants, buckets, and keys are made inside a running server, drift, and hold no label (DESIGN:270, 1190)
- An option's form annotation reaches each generated builder's doc comment and each refusal at planning (ARCH:504, DESIGN:197), and `zirbana.schema.json` states per builder "the forms that support each option, and the outputs a member gives an accessor" (ARCH:196)
- A member is one file until its second form, then a folder of one file per form named by its selecting value (STANDARD:46, BRIEF:274, ARCH:406)
- A product that fills two categories keeps its pin and image in one module both members read, as Vector keeps `kafka.rs` beside `sources/kafka` and `sinks/kafka` (ARCH:407)
- No cluster form file exists before step [08] of `ARCHITECTURE.md` section 08 (ARCH:506)
- Adding a member edits its own files and one list, and owns its option types (ARCH:476), and option types of members sit in `catalog` (ARCH:181)
- `catalog` and `providers` link no crate that does I/O, which `deny.toml` checks (ARCH:463)

### [01.2]-[TRAITS_AND_TYPES]

What the specs place in `types` for the member interface:

| [INDEX] | [ITEM]                     | [STATED]                                                                                                   | [SOURCE]                      |
| :-----: | :------------------------- | :--------------------------------------------------------------------------------------------------------- | :---------------------------- |
|  [01]   | Traits of procedures       | Sit in `types`: drivers implement them, forms in `catalog` are written against them, `executor` calls them | ARCH:462, 117, 390, BRIEF:265 |
|  [02]   | Procedures covered         | Share procedure, backup, restore, upgrade                                                                  | ARCH:117, 503                 |
|  [03]   | Share procedure's steps    | Observe, create, retire                                                                                    | DESIGN:265, 1190              |
|  [04]   | A procedure in a plan      | Named as data, and `executor` looks it up                                                                  | ARCH:82, 464                  |
|  [05]   | Refusal                    | One variant naming its subject (part, option, form, field, supervisor), built where the rule is tested     | STANDARD:38                   |
|  [06]   | Refusal's subject as text  | `Refusal` holds what it found as text, open for phase [04] with the resolver's refusals                    | STANDARD:186                  |
|  [07]   | Shape a consumer states    | One type in `types`, `catalog`, or `providers`, and no second type restates it                             | STANDARD:36                   |
|  [08]   | Type ahead of its consumer | Refused: a type enters with the consumer that reads it, in that consumer's commit                          | STANDARD:35, CLAUDE.md:37     |

- No line names the traits, their methods, or what a step of a procedure is: `ARCHITECTURE.md` states "a driver carries out each step" (ARCH:503) and no list of steps
- Procedures have no consumer in phase [04]: `executor` carries out a plan from phase [05] on and calls procedures from phase [06] on (decision [398]), while options, pins, and resources have the resolver as their consumer in phase [04] (ARCH:502)
- `crates/types/src/lib.rs:1` states "the traits of procedures" in its crate doc, and the crate holds none on 2026-11-24
- `crates/catalog/src` holds one doc-only file per member and per base on 2026-11-24, and `crates/resolver/src/lib.rs` holds three `use ... as _` lines alone

## [02]-[MEMBERS]

### [02.1]-[CATEGORIES]

The categories phase [04] touches, as `DESIGN.md` section 06.1 states each:

| [INDEX] | [CATEGORY]            | [ASKED_BY]  | [DEFAULT]  | [SHARE_KIND]       | [RUNS_AS]         | [PROPERTIES]                                                      | [SOURCE]                   |
| :-----: | :-------------------- | :---------- | :--------- | :----------------- | :---------------- | :---------------------------------------------------------------- | :------------------------- |
|  [01]   | Relational database   | App         | PostgreSQL | Database and roles | Server or vendor  | `HOST`, `PORT`, `USER`, `PASSWORD`, `DATABASE`, `URL`, `POOL_URL` | DESIGN:224, 208, SHAPE:409 |
|  [02]   | Object storage        | App         | SeaweedFS  | Bucket and key     | Server or vendor  | `BUCKET` named, the rest unstated                                 | DESIGN:228, SHAPE:405      |
|  [03]   | Cache                 | App         | Valkey     | Key prefix         | Server or vendor  | "an address, a credential, and a key prefix", no names            | DESIGN:229, 347            |
|  [04]   | Queue                 | App         | PostgreSQL | Queue              | Share of a server | `STORE`, `URL`, `NAME`                                            | DESIGN:230, 208, SHAPE:465 |
|  [05]   | Stream                | App         | Valkey     | Stream             | Server            | `STORE`, `URL`, `NAME`                                            | DESIGN:231, 208            |
|  [06]   | Reverse proxy and TLS | Environment | Traefik    | Route per app      | Server or vendor  | None: no app requests it                                          | DESIGN:232, 296            |

- A connection value is `ZIRBANA_<KEY>_<PROPERTY>`, from the `needs` key and one property of its category (DESIGN:202, SHAPE:405)
- Each category's vocabulary is "modelled on Aspire's connection properties" (DESIGN:207)
- Rows with one member need no selection, and a consumer selects only by naming another member or another form in an environment (DESIGN:250)
- Backup is no app request: each form of a stateful member states how, and `backup` of an environment states where (DESIGN:246), with share "Path per instance" (DESIGN:235)

### [02.2]-[POSTGRESQL]

Every fact of the PostgreSQL member, from `DESIGN.md` section 06.6 unless cited otherwise:

| [INDEX] | [CONCERN]        | [STATED]                                                                                                                 | [SOURCE]                        |
| :-----: | :--------------- | :----------------------------------------------------------------------------------------------------------------------- | :------------------------------ |
|  [01]   | Request options  | `extensions`, a list of names, and `structure`, a folder or `{ folder, allow }`                                          | SHAPE:173, 216, 217             |
|  [02]   | Instance options | `on`, `major`, `serves`, and "its own values" for a tuned instance                                                       | SHAPE:124, 138, 150, DESIGN:105 |
|  [03]   | Member values    | None drawn under `members` for PostgreSQL, which is the sole member of its category                                      | DESIGN:224, 240                 |
|  [04]   | Image pin        | Official `postgres` image at tag `19rc2`, with PGDG packages added, built by this repository                             | DESIGN:371, 387                 |
|  [05]   | Image contents   | Server from PGDG component `19`, extensions from `main`, pgBackRest and PgBouncer as PGDG packages, pgschema as a binary | DESIGN:388, 389, ARCH:172       |
|  [06]   | Kept majors      | The old major's image kept in the catalog for `pg_upgrade`                                                               | DESIGN:380, 452                 |
|  [07]   | Forms            | `machine`: its image in a container with a volume. `cluster`: the same image as a StatefulSet. Operator form later       | DESIGN:273, 274, ARCH:506       |
|  [08]   | Hosted form      | A vendor's service, its options alone, TLS from the vendor                                                               | DESIGN:373, 275, 198            |
|  [09]   | Transport        | TCP with SCRAM on a Docker network, the private network address across machines, no Unix socket                          | DESIGN:373, 406                 |
|  [10]   | Endpoints        | `URL` is direct, `POOL_URL` pooled by PgBouncer in transaction mode                                                      | DESIGN:374, 407                 |
|  [11]   | Roles            | Migrator owns schema, runtime holds data privileges alone                                                                | DESIGN:375                      |
|  [12]   | Tuning           | Memory computed when the container starts, from its host, and resolving reads no machine                                 | DESIGN:376, 409, ARCH:80        |
|  [13]   | Preset settings  | `io_min_workers`, `io_max_workers`, lz4 TOAST, JIT off, `max_locks_per_transaction` 128, SCRAM alone                     | DESIGN:400-403                  |
|  [14]   | Telemetry        | `pg_stat_statements` and `auto_explain` on                                                                               | DESIGN:381                      |
|  [15]   | Server defaults  | UUIDv7, data checksums, asynchronous I/O                                                                                 | DESIGN:382                      |
|  [16]   | Extensions       | Installed in the instance's image, preloaded per instance, created per database. An instance installs its apps' union    | DESIGN:372, 392-394             |
|  [17]   | Extension list   | Confirmed for 19: pgvector 0.8.7, PostGIS 3.7.0, pg_cron 1.6.8, pg_partman 5.5.0. Refused: TimescaleDB, `pg_search`      | DESIGN:395, 396                 |
|  [18]   | Preload          | A preloaded extension takes effect at a restart of that instance                                                         | DESIGN:397                      |
|  [19]   | Structure        | pgschema in a one-off container from the instance's image, on its network, adds before a release and removes after       | DESIGN:379, 420, 422            |
|  [20]   | Backup           | WAL archive as standing configuration, base backups from a timer per stateful instance, verify after each                | DESIGN:377, 425, 426            |
|  [21]   | Upgrade          | `pg_upgrade --swap --jobs` in a one-off container, refuses btree_gist on `inet` or `cidr`, reindexes three index kinds   | DESIGN:380, 431-433             |
|  [22]   | Readiness        | Unstated                                                                                                                 | DESIGN:264                      |
|  [23]   | Share kind       | Database and roles                                                                                                       | DESIGN:224                      |
|  [24]   | Share procedure  | Database, roles, and grants made by SQL when the server is ready, as Aspire does                                         | DESIGN:270, 271                 |
|  [25]   | Lifetime         | Part instance stable, development part ephemeral over a kept volume, fixture ephemeral                                   | DESIGN:963, 966, 967            |
|  [26]   | Keep default     | Boot, always, with a stop time limit a slow store passes                                                                 | DESIGN:659                      |
|  [27]   | Fixture          | A fresh database per test from a template on one server per run, or a container per scope by `instance: 'own'`           | SHAPE:543, 544, DESIGN:1213     |

### [02.3]-[QUEUE_ON_POSTGRESQL]

| [INDEX] | [CONCERN]       | [STATED]                                                                                    | [SOURCE]                         |
| :-----: | :-------------- | :------------------------------------------------------------------------------------------ | :------------------------------- |
|  [01]   | Request         | `queue()` unnamed and private, or `queue('<name>')` named and shared by passing the value   | SHAPE:169, 174, 213, 214         |
|  [02]   | Options         | None drawn in a document. `retention`, `key`, and `delay` belong to the worker library      | shapes 07[06], SHAPE:428, 449    |
|  [03]   | Form            | A share on the environment's PostgreSQL instance, with no instance of its own               | DESIGN:356, 1186                 |
|  [04]   | Endpoint        | The direct endpoint, never the pooled one                                                   | DESIGN:356, 408                  |
|  [05]   | Install         | The engine installs the queue's SQL in a backend, SQL-only                                  | DESIGN:361, 378, ARCH:330        |
|  [06]   | Tool            | pgmq, which states PostgreSQL 14 to 18 at the version `DESIGN.md` read                      | DESIGN:378, 414                  |
|  [07]   | Image pin       | None of its own: pgmq is SQL inside PostgreSQL's image or installed into it                 | DESIGN:389                       |
|  [08]   | Properties      | `STORE`, `URL`, `NAME`, where `STORE` is the member's word, `'postgres'`                    | DESIGN:208, 360, SHAPE:465       |
|  [09]   | Readiness       | Unstated                                                                                    | DESIGN:264                       |
|  [10]   | Backup, upgrade | Unstated for the queue: it is a share, and backup and upgrade belong to the instance's form | DESIGN:269                       |
|  [11]   | Queue name rule | pgmq refuses a name over 47 characters or one holding `$`, `;`, `--`, or `'`                | `research/worker-contract.md` 02 |

### [02.4]-[VALKEY]

| [INDEX] | [CONCERN]      | [CACHE]                                                                  | [STREAM]                                              | [SOURCE]                                        |
| :-----: | :------------- | :----------------------------------------------------------------------- | :---------------------------------------------------- | :---------------------------------------------- |
|  [01]   | Request        | `cache()`, no option drawn                                               | `stream()`, no option drawn                           | SHAPE:174, shapes 02.6                          |
|  [02]   | Catalog states | Interface (Redis protocol), members, memory limit, eviction, persistence | No eviction, an append-only file                      | DESIGN:345, 357                                 |
|  [03]   | Image pin      | One pin for both categories                                              | One pin for both categories                           | DESIGN:359                                      |
|  [04]   | Version read   | `9.1.3`, row [41] of `DESIGN.md` section 17                              | Same                                                  | DESIGN:1305                                     |
|  [05]   | Forms          | Server or vendor, any vendor service that speaks its protocol            | Server alone, "an instance form of its own"           | DESIGN:229, 349, 231, 357                       |
|  [06]   | Instance       | Unstated beyond "Server"                                                 | Never a cache instance                                | DESIGN:358                                      |
|  [07]   | Share kind     | Key prefix                                                               | Stream                                                | DESIGN:229, 231                                 |
|  [08]   | Properties     | Address, credential, key prefix, with no names                           | `STORE`, `URL`, `NAME`, `STORE` the member's word     | DESIGN:347, 208, 360                            |
|  [09]   | App row        | Identical for self-hosted and hosted forms                               | Unstated                                              | DESIGN:348, 1169                                |
|  [10]   | Readiness      | Unstated                                                                 | Unstated                                              | DESIGN:264                                      |
|  [11]   | Backup         | Unstated                                                                 | Unstated                                              | DESIGN:280                                      |
|  [12]   | Consumer group | None                                                                     | Created by the worker library under the worker's name | SHAPE:489, `research/worker-contract.md` 01[23] |

- Durable key-value data is "a separate request with backup", since eviction and durability conflict in one instance (DESIGN:350)
- BullMQ requires `maxmemory-policy noeviction` and persistence of the Redis that holds its work (DESIGN:358)

### [02.5]-[SEAWEEDFS]

| [INDEX] | [CONCERN]  | [STATED]                                                      | [SOURCE]              |
| :-----: | :--------- | :------------------------------------------------------------ | :-------------------- |
|  [01]   | Request    | `bucket()`, no option drawn                                   | SHAPE:174             |
|  [02]   | Standing   | Default member, Apache-2.0, `4.53` of 2026-11-08 read         | DESIGN:337, 1185      |
|  [03]   | Scope      | One binary serving S3, POSIX files, and S3 Tables             | DESIGN:337            |
|  [04]   | Others     | RustFS and Garage as members, `rustfs()` as a member value    | DESIGN:228, SHAPE:122 |
|  [05]   | Forms      | Server or vendor, and `cloudflare.r2()` drawn as a form value | DESIGN:228, SHAPE:121 |
|  [06]   | Share kind | Bucket and key                                                | DESIGN:228            |
|  [07]   | Properties | `BUCKET` named, address and credentials unnamed               | SHAPE:405             |
|  [08]   | Image pin  | Unstated beyond "one pin file per member"                     | DESIGN:261            |
|  [09]   | Resources  | Unstated beyond a container with a volume                     | DESIGN:273            |
|  [10]   | Readiness  | Unstated                                                      | DESIGN:264            |
|  [11]   | Backup     | Unstated, where entry needs "a stated backup path"            | DESIGN:280            |

### [02.6]-[TRAEFIK]

| [INDEX] | [CONCERN]    | [STATED]                                                                                     | [SOURCE]                   |
| :-----: | :----------- | :------------------------------------------------------------------------------------------- | :------------------------- |
|  [01]   | Asked by     | The environment, never an app                                                                | DESIGN:232, 296            |
|  [02]   | Standing     | Default, built first, nginx at step [07]                                                     | DESIGN:291, BRIEF:221      |
|  [03]   | Version      | 3.8 at `rc.3`, with `v3.7.19` stable, read 2026-11-14                                        | ARCH:533                   |
|  [04]   | Instances    | Under `'machine'` one per machine on ports 80 and 443, for apps placed there                 | DESIGN:292, 518            |
|  [05]   | Route source | File provider, files the engine writes, read without restart, never container labels         | DESIGN:309, 299, 300       |
|  [06]   | Certificates | ACME resolver with the TLS challenge, account and keys on a kept volume, on a public address | DESIGN:310, 320            |
|  [07]   | Entrypoints  | Ports 80 and 443, HTTP redirected to HTTPS                                                   | DESIGN:319                 |
|  [08]   | Exposure     | A container is routed only when a route value names it                                       | DESIGN:321                 |
|  [09]   | Timeouts     | Read timeout with a member default, raised by one value for long uploads, its name unstated  | DESIGN:322                 |
|  [10]   | Readiness    | Ping check of the proxy, health path per route                                               | DESIGN:323                 |
|  [11]   | Access       | Forward auth chain that strips identity headers, then checks                                 | DESIGN:311, 324            |
|  [12]   | DNS          | One record per route, pointing at its machine                                                | DESIGN:325, 292, SHAPE:323 |
|  [13]   | Static files | A file-server container, none built in                                                       | DESIGN:312, 302            |
|  [14]   | Cluster form | Kubernetes Gateway provider, certificates by cert-manager                                    | DESIGN:313, 293            |
|  [15]   | Hosted form  | A vendor proxy in front of a machine                                                         | DESIGN:294                 |
|  [16]   | Options      | `responseCache`, outside the first build. Load balancing, as a setting of the member         | DESIGN:110, 329, 303       |
|  [17]   | Share kind   | Route per app, a plain value of hostname, port, health path, access policy                   | DESIGN:232, 298            |
|  [18]   | Backup       | Unstated                                                                                     | DESIGN:280                 |

- The preset table of `DESIGN.md` section 06.3 rests on one project's Traefik, "whose values are evidence and never defaults" (DESIGN:315)

### [02.7]-[UPSTREAM]

Newest release of each member image and tool on 2026-11-24, from Docker Hub's tag API (`hub.docker.com/v2/repositories/<repo>/tags/<tag>`) and GitHub's release API:

| [INDEX] | [THING]    | [NEWEST]                                 | [DATE]     | [DIGEST_OF_TAG]                                                           | [SPECS_SAY]              |
| :-----: | :--------- | :--------------------------------------- | :--------- | :------------------------------------------------------------------------ | :----------------------- |
|  [01]   | PostgreSQL | `19.0`, image `postgres:19.0`            | 2026-11-19 | `sha256:e99b33203b969310f42fd7edf8b3a295ee81a9909a3e2569b3ce87f25b1f4ca0` | `19rc2`, DESIGN:371, 387 |
|  [02]   | Valkey     | `9.2.0`, image `valkey/valkey:9.2.0`     | 2026-11-19 | `sha256:1c2b25b09f354c66fe994733acdf12fcfd4bdf6f3bd92b88a93a70378d884056` | `9.1.3`, DESIGN:1305     |
|  [03]   | SeaweedFS  | `4.55`, image `chrislusf/seaweedfs:4.55` | 2026-11-23 | `sha256:7ca46aeae2f223b37e5d91593c17ab37738eec6df6ab69b48a0487f7643342b9` | `4.53`, DESIGN:337       |
|  [04]   | Traefik    | `v3.8.0`, image `traefik:v3.8.0`         | 2026-11-23 | `sha256:cd3078e07dfe0c551b1df6fca2697c52f35da0a18c7bd81da4d3b1f012405098` | `rc.3`, ARCH:533         |
|  [05]   | pgmq       | `v1.13.2`                                | 2026-11-18 | None                                                                      | `v1.13.1`, DESIGN:1352   |
|  [06]   | pgschema   | `v1.15.0`, and `v2.0.0` as a prerelease  | 2026-11-22 | None                                                                      | `1.14.1`, DESIGN:418     |
|  [07]   | pgBackRest | `release/2.60.1`                         | 2026-11-16 | None                                                                      | `2.60.0`, DESIGN:1363    |
|  [08]   | PgBouncer  | `1.26.1`                                 | 2026-10-14 | None                                                                      | `1.26.1`, DESIGN:1364    |

- PostgreSQL 19 was released on 2026-11-19 (<https://www.postgresql.org/about/news/postgresql-19-released-3449/>), and Docker Hub holds tags `19`, `19.0`, `19-trixie`, `19-bookworm`, and `19-alpine` beside `19rc2`
- The digest of `postgres:19.0` was updated on 2026-11-24, and a tag's digest moves while its name holds
- `valkey/valkey` is the Valkey project's own Docker Hub repository, and `library/valkey` answers 404
- Release notes of pgschema `v1.15.0` and `v2.0.0`, pgBackRest `2.60.1`, and pgmq `v1.13.2` hold no line naming PostgreSQL 19
- SeaweedFS `4.55` has a `weed mini` command, "a complete SeaweedFS setup optimized for S3 beginners and small/dev use cases", with S3 on port 8333, master on 9333, and filer on 8888 (`seaweedfs/seaweedfs@4.55:weed/command/mini.go:345-346, 450, 476, 538`)
- Valkey `9.2.0` defaults to `port 6379`, `protected-mode yes`, `appendonly no`, and a commented `maxmemory-policy noeviction` (`valkey-io/valkey@9.2.0:valkey.conf:112, 139, 1450, 1687`)
- Traefik `v3.8.0` serves its ping on entry point `traefik` by default, and answers 503 while it terminates (`traefik/traefik@v3.8.0:pkg/ping/ping.go:19, 20`)

## [03]-[RULES]

Every rule the resolver applies, as precondition, action, and result. `ARCHITECTURE.md` places these in Resolve: "defaults of each catalog member, choice of form per environment, placement on machines, and refusal of an option a form lacks" (ARCH:80).

### [03.1]-[FORM_CHOICE]

Choice of form follows one order, most specific winning (DESIGN:184-187):

| [INDEX] | [PRECONDITION]                                              | [ACTION]                                                  | [RESULT]                                               | [SOURCE]                        |
| :-----: | :---------------------------------------------------------- | :-------------------------------------------------------- | :----------------------------------------------------- | :------------------------------ |
|  [01]   | `forms` of the environment holds a value for the category   | Take that form value                                      | That vendor's form for the category                    | DESIGN:185, SHAPE:135           |
|  [02]   | No `forms` value, and the member has more than one form     | Map `hosting` and `scheduling` through the member's forms | `machine`, `cluster`, or the one vendor that offers it | DESIGN:186, 539, SHAPE:157      |
|  [03]   | The member has one form                                     | Take it, and `hosting` has no effect                      | The sole form                                          | DESIGN:187                      |
|  [04]   | `hosting: 'vendor'` and two vendors of the backend offer it | Refuse by name                                            | No form                                                | SHAPE:157                       |
|  [05]   | `hosting: 'vendor'` and no vendor of the backend offers it  | Refuse by name                                            | No form                                                | SHAPE:158, DESIGN:191, 1232     |
|  [06]   | `scheduling: 'cluster'` before step [08]                    | Refuse by name, as any form a member lacks                | No form                                                | ARCH:570, DESIGN:583, BRIEF:276 |
|  [07]   | A request option the chosen form lacks                      | Refuse with part, option, and form named                  | No form                                                | DESIGN:196, SHAPE:597, BRIEF:96 |
|  [08]   | A category no app and no environment asks for               | Nothing                                                   | Nothing created                                        | DESIGN:199                      |

- The member of a category is the catalog default until `members` names another (BRIEF:69, SHAPE:136, 159)
- Hosted forms ignore scheduling (DESIGN:275, 538), and each self-hosted member has a form per value of `scheduling` (DESIGN:537, 1183)
- The value that selects a form is `machine`, `cluster`, or a vendor's name (DESIGN:262), and `local` is `'machine'` (DESIGN:547)
- Radius applies that order to parameters and Humanitec to definitions (DESIGN:189)

### [03.2]-[DEFAULTS]

Defaults of fields a document can leave out, with what each default depends on. `shapes` 02 holds each field's [DEFAULT] cell, and rows here name the input the resolver needs to compute it:

| [INDEX] | [FIELD]                      | [DEFAULT]                                                                   | [DEPENDS_ON]                                  | [SOURCE]                       |
| :-----: | :--------------------------- | :-------------------------------------------------------------------------- | :-------------------------------------------- | :----------------------------- |
|  [01]   | Environment `on`             | Its one machine                                                             | Count of `machines`, `scheduling`             | shapes 02.2[03], SHAPE:309     |
|  [02]   | `hosting`, `scheduling`      | `'self'`, `'machine'`                                                       | Nothing                                       | shapes 02.2[04], [05]          |
|  [03]   | `servers`                    | Its one machine                                                             | Count of `machines`                           | shapes 02.2[06], shapes 07[40] |
|  [04]   | `forms`                      | None, or "Catalog defaults"                                                 | Contradiction [10] of `shapes` 08             | SHAPE:135, DESIGN:97           |
|  [05]   | `members`                    | Catalog default per category                                                | The installed catalog                         | SHAPE:136, BRIEF:245           |
|  [06]   | `backup`                     | None, and a plan warns                                                      | Whether a stateful instance exists            | SHAPE:137, DESIGN:428          |
|  [07]   | `instances`                  | Derived, section 03.3                                                       | Requests of the environment's apps            | SHAPE:147                      |
|  [08]   | `apps` of an environment     | Every app of the backend                                                    | Nothing                                       | SHAPE:146                      |
|  [09]   | `routes`                     | Derived, section 03.5                                                       | Processes with a port, count of zones         | SHAPE:320                      |
|  [10]   | `settings` of an environment | Each app's own                                                              | `setting(default)` of the app                 | SHAPE:142, 341                 |
|  [11]   | Instance `on`                | `on` of its environment                                                     | Environment `on`                              | DESIGN:104                     |
|  [12]   | Instance `major`             | The catalog's major at creation                                             | The history's held major of a live instance   | DESIGN:105, 449, ARCH:128      |
|  [13]   | Instance `serves`            | Every app                                                                   | Count of instances of one member              | DESIGN:105, 154                |
|  [14]   | `processes`                  | One `web` process                                                           | Nothing                                       | SHAPE:222                      |
|  [15]   | `replicas`                   | One                                                                         | Nothing                                       | SHAPE:219                      |
|  [16]   | `keep.start`, `keep.restart` | Per kept thing, eight rows                                                  | Kind of thing, `local` or a machine           | DESIGN:653-662                 |
|  [17]   | `keep.attempts`              | `'unlimited'`                                                               | Nothing                                       | DESIGN:633                     |
|  [18]   | `keep.ready`                 | Ready once started                                                          | Nothing                                       | DESIGN:634                     |
|  [19]   | `keep.stop`                  | `TERM`, 10 seconds                                                          | Nothing stated, a part's slow store raises it | DESIGN:635, 659                |
|  [20]   | Container `lifetime`         | "Per row of section 11", with no declared-container row                     | Gap [14] of `shapes` 07                       | DESIGN:107                     |
|  [21]   | Container and daemon `on`    | `on` of its environment                                                     | Environment `on`                              | DESIGN:104, 679                |
|  [22]   | Daemon `scope`               | `'user'` on `local`, `'system'` on a machine                                | `local` or a machine                          | DESIGN:672                     |
|  [23]   | Daemon `env`, `cwd`, `user`  | A default `PATH`, the product's folder, invoking user or root               | Scope, host                                   | DESIGN:673-675                 |
|  [24]   | Daemon `logs.max`            | 50 MB                                                                       | Nothing                                       | DESIGN:678                     |
|  [25]   | `account.network`            | None: machines at their public address                                      | Nothing                                       | DESIGN:94, 524                 |
|  [26]   | `account.store`              | Files under the user's home, for `local` alone                              | Whether any environment has machines          | DESIGN:94, 1202                |
|  [27]   | `account.registry`           | A tunnelled registry under `'machine'`                                      | `scheduling`                                  | DESIGN:883, 884                |
|  [28]   | Part options                 | "Catalog members hold every setting a writer never repeats"                 | The member                                    | DESIGN:158                     |
|  [29]   | Part instance lifetime       | Stable in an environment, ephemeral container over a kept volume under `up` | Environment and act                           | DESIGN:963, 966                |

- `crates/types/src/keep.rs:3` states that a field left out "stays absent: its default depends on what is kept and where, which the resolver knows"
- Defaults of `local.docker` belong to the `docker` driver of phase [05] and the guest size is unstated (shapes 02.1[12]-[15])

### [03.3]-[DERIVED_INSTANCES]

| [INDEX] | [PRECONDITION]                                         | [ACTION]                                                   | [RESULT]                                                   | [SOURCE]                  |
| :-----: | :----------------------------------------------------- | :--------------------------------------------------------- | :--------------------------------------------------------- | :------------------------ |
|  [01]   | A first request for a member in an environment         | Create one shared instance there                           | One instance, named by no row                              | SHAPE:147, DESIGN:153     |
|  [02]   | An `instance(member, name)` row for that member        | Replace the derived instance                               | The writer's instance                                      | SHAPE:149, DESIGN:154     |
|  [03]   | A second instance of one member                        | Read its `serves`                                          | That instance serves the apps or named requests listed     | SHAPE:150, DESIGN:155     |
|  [04]   | An app asks for a share                                | Place a share on its instance, never a server              | A database, a bucket, a key prefix                         | DESIGN:151, 1159          |
|  [05]   | A queue request                                        | Place a share on the environment's PostgreSQL instance     | A queue, no instance of its own                            | DESIGN:356, 1186          |
|  [06]   | A stream request                                       | Place it on an instance of its own, never a cache instance | A Valkey instance with no eviction and an append-only file | DESIGN:357, 358           |
|  [07]   | Apps of one PostgreSQL instance list extensions        | Install the union in its image, create each database's own | One extension set per instance                             | DESIGN:393                |
|  [08]   | A routed process placed on a machine under `'machine'` | Run one proxy instance on that machine                     | Traefik on ports 80 and 443 of that machine                | DESIGN:292                |
|  [09]   | An unnamed request                                     | Give it the id `<app>.<key>`                               | A share private to its app                                 | SHAPE:213, DESIGN:156     |
|  [10]   | A named request passed by two apps                     | Share it                                                   | One share for the backend                                  | SHAPE:214, DESIGN:1174    |
|  [11]   | An instance whose row is removed                       | Mark it retired, delete no data                            | A retired mark in the history                              | DESIGN:971, 963, ARCH:128 |

- Environments own instances, and an instance outlives every app with a share of it (DESIGN:152)
- Score provisions `postgres` as a database on a shared instance and `postgres-instance` as a dedicated one, and Aspire draws a server with child databases (DESIGN:161)

### [03.4]-[PLACEMENT]

| [INDEX] | [PRECONDITION]                                                | [ACTION]                                                                          | [RESULT]                           | [SOURCE]                        |
| :-----: | :------------------------------------------------------------ | :-------------------------------------------------------------------------------- | :--------------------------------- | :------------------------------ |
|  [01]   | `'machine'` with one machine                                  | Place every self-hosted thing on it                                               | `on` implied                       | DESIGN:145, SHAPE:309           |
|  [02]   | `'machine'` with several machines and no `on`                 | Refuse, naming the environment                                                    | No plan                            | SHAPE:310, DESIGN:146           |
|  [03]   | A thing states `on` (instance, container, daemon)             | Place it on that machine                                                          | That machine                       | SHAPE:311, DESIGN:147           |
|  [04]   | A `place(process, machine)` row                               | Run that process's replicas on the machines its rows name                         | Those machines                     | SHAPE:312, 313, DESIGN:543      |
|  [05]   | Replicas of a routed process on two machines, `'machine'`     | Refuse                                                                            | No plan                            | SHAPE:313, DESIGN:544, 1197     |
|  [06]   | Two machines hold parts or processes and no `network`         | Refuse at planning                                                                | No plan                            | SHAPE:314, DESIGN:526, 1201     |
|  [07]   | `'cluster'`                                                   | Refuse an environment's `on`, read `on` and `place` as a required node constraint | A node selector on an engine label | SHAPE:315, 316, DESIGN:570, 571 |
|  [08]   | `local`                                                       | Place on this computer, the one implied machine                                   | This computer                      | SHAPE:262, 263, DESIGN:621      |
|  [09]   | A hosted form                                                 | Place nothing on a machine                                                        | An instance at a vendor            | DESIGN:173, 275                 |
|  [10]   | A stateful instance's machine or form changes, no move stated | Refuse by name                                                                    | No plan                            | SHAPE:318, DESIGN:1059, 1211    |

- Each level reads outputs of its dependency alone: apps read connection values, instances machine facts, machines account facts (DESIGN:159)
- A machine is in one environment (SHAPE:152, DESIGN:149)

### [03.5]-[ROUTES]

| [INDEX] | [PRECONDITION]                                                   | [ACTION]                      | [RESULT]                                     | [SOURCE]                    |
| :-----: | :--------------------------------------------------------------- | :---------------------------- | :------------------------------------------- | :-------------------------- |
|  [01]   | An app has one process with a port, and the account has one zone | Derive its route              | A route, a certificate, and a DNS record     | SHAPE:320, DESIGN:296, 1171 |
|  [02]   | A second zone, a second process with a port, or a container      | Derive nothing                | Only a `route` row routes it                 | SHAPE:321, DESIGN:297       |
|  [03]   | A `route(zone, target, { host, path })` row                      | Route that host and path      | A route on the proxy of the target's machine | SHAPE:319, DESIGN:297       |
|  [04]   | A process with no port                                           | Give it no route              | Connection values alone                      | SHAPE:220                   |
|  [05]   | Any route                                                        | Write it in the member's form | A file of Traefik's file provider            | DESIGN:298, 299, 309        |
|  [06]   | Any route under `'machine'`                                      | Point its name at the machine | One DNS record per route                     | DESIGN:292, 325             |

- A path inside one port is app code, and a path that splits one host name across processes is a declared route (SHAPE:322, DESIGN:940)
- Static sites are apps routed to a file-server container (DESIGN:302)

### [03.6]-[VARIABLES]

What a process receives:

| [INDEX] | [VARIABLE]                     | [FROM]                                                                            | [SOURCE]                           |
| :-----: | :----------------------------- | :-------------------------------------------------------------------------------- | :--------------------------------- |
|  [01]   | `ZIRBANA_<KEY>_<PROPERTY>`     | Each `needs` key, each property of its category                                   | SHAPE:404, DESIGN:202              |
|  [02]   | `ZIRBANA_<SETTING>`            | Each setting and secret, with the environment's `set` rows applied                | SHAPE:405, DESIGN:203              |
|  [03]   | Casing                         | Upper case with an underscore at each word boundary, by `heck`                    | SHAPE:406, DESIGN:204, STANDARD:65 |
|  [04]   | Every process of one app       | The same needs                                                                    | DESIGN:937, SHAPE:220              |
|  [05]   | Derived values                 | Image, restart policy, credentials, telemetry endpoint, queue address             | DESIGN:938                         |
|  [06]   | A build                        | A setting that `env` of the source names, at its value in that environment        | SHAPE:344, DESIGN:750              |
|  [07]   | A declared container           | Each variable its `env` maps to a value or an output of a part                    | SHAPE:277, DESIGN:210              |
|  [08]   | A release                      | Settings and connection values as its variables; a changed value is a new release | DESIGN:898                         |
|  [09]   | `URL` of a relational database | The direct endpoint, and `POOL_URL` the pooled one                                | DESIGN:407                         |
|  [10]   | A queue or a stream            | `{ store, url, name }`, `store` the member's word                                 | DESIGN:360, SHAPE:464              |

- Generated credentials of a part are held in `store`, since a live system never hands one out (ARCH:129), and a password is no value the pure resolver computes
- A process on another machine reaches a part at the private network address, which the baseline binds (DESIGN:525, 373), and that address is a machine fact in state (DESIGN:497)
- `exec <app>` sets an app's connection values and settings on this computer with no `.env` file (SHAPE:380)

### [03.7]-[UNITS]

What "resources grouped into units" holds:

| [INDEX] | [THING]          | [STATE_UNIT]        | [SOURCE]          |
| :-----: | :--------------- | :------------------ | :---------------- |
|  [01]   | Account resource | Account             | DESIGN:961        |
|  [02]   | Machine          | One per machine     | DESIGN:962        |
|  [03]   | Part instance    | One per environment | DESIGN:963        |
|  [04]   | App release      | One per app         | DESIGN:964        |
|  [05]   | Sandbox          | None of a backend   | DESIGN:965        |
|  [06]   | Development part | None                | DESIGN:966        |
|  [07]   | Fixture          | None                | DESIGN:967        |
|  [08]   | Bootstrap        | Bootstrap unit      | DESIGN:1082, 1084 |

- Resolve gives "Concrete resources grouped into units", and Plan takes them with live state and gives "Changes per unit, in order" (ARCH:74, 75)
- State units follow lifetimes, since a plan for one unit cannot destroy things of another (DESIGN:970)
- Units apply in dependency order: account, machines, environments, apps (DESIGN:1043)
- A plan takes nothing or one unit name (DESIGN:1071), and each unit has one engine lock (ARCH:130)
- OpenTofu runs per unit with Terraform JSON, and values of one unit reach the next as known values (ARCH:144, 151)
- Phase [04] of `STANDARD.md` lists "Member interface, four members as data, form choice, placement, refusals" and no units (STANDARD:142)

## [04]-[REFUSALS]

### [04.1]-[INPUT_EACH_NEEDS]

Rows of `shapes` 05.2, 05.3, and 05.5, by the input that settles each. The resolver reads no clock, file, socket, or variable (STANDARD:41, ARCH:80), and a refusal it raises reads the document, the catalog, and values handed to it:

| [INDEX] | [ROWS]                             | [SUBJECT]                                           | [INPUT_NEEDED]                                        |
| :-----: | :--------------------------------- | :-------------------------------------------------- | :---------------------------------------------------- |
|  [01]   | 05.2[02], [03]                     | `hosting`, vendors of the backend                   | Document and catalog                                  |
|  [02]   | 05.2[04], [05]                     | `machines`, `on`, `place`, `account.network`        | Document                                              |
|  [03]   | 05.2[07], [09], [13], 05.3[20]     | Option, form, `scheduling`, `extensions`, `keep`    | Document and catalog                                  |
|  [04]   | 05.3[01] to [09], 05.5[03] to [06] | `on`, `servers`, `lifetime`, `keep` under a cluster | Document, and all fall under 05.2[09] until step [08] |
|  [05]   | 05.3[10] to [15], 05.5[07]         | `keep` and daemon fields under launchd or systemd   | Document, and the operating system of `local`         |
|  [06]   | 05.3[16] to [19], 05.5[01], [02]   | `keep` of a container, `user`, build `env`          | Document                                              |
|  [07]   | 05.2[11]                           | A feature one guest system lacks                    | The guest system of this computer                     |
|  [08]   | 05.2[06], [12], 05.5[09]           | Changed machine or form, catalog major, upgrade     | History of held majors, live instance state           |
|  [09]   | 05.2[08]                           | `secret()` with no value                            | Secret store                                          |
|  [10]   | 05.2[01]                           | Plan or region                                      | The vendor's answer                                   |
|  [11]   | 05.5[10] to [12]                   | Snapshot paths, a live database, stale files        | Working tree, live database, repository files         |
|  [12]   | 05.2[14]                           | No `backup`: a warning                              | Document and catalog                                  |

- Which computer `local` is decides launchd or systemd (DESIGN:597, 598), and no line states how that fact reaches a pure resolver
- `ARCHITECTURE.md` names Resolve as where "refusal of an option a form lacks" happens (ARCH:80), and `DESIGN.md` names every other refusal "at planning" without naming the stage of section 02.1 of `ARCHITECTURE.md`

### [04.2]-[MISSED]

Refusals no row of `shapes` 05 lists, each with what it reads and the line that makes the case possible:

| [INDEX] | [CASE]                                                                                   | [SUBJECT]                  | [READS]              | [SOURCE]                                    |
| :-----: | :--------------------------------------------------------------------------------------- | :------------------------- | :------------------- | :------------------------------------------ |
|  [01]   | `on` of an instance, a container, or a daemon names a machine outside its environment    | `on`                       | Document             | SHAPE:152, 311, DESIGN:149                  |
|  [02]   | A `place` row names a machine outside its environment                                    | `place`                    | Document             | SHAPE:140, 152                              |
|  [03]   | A `place` row names a process of an app the environment's `apps` leaves out              | `place`, `apps`            | Document             | SHAPE:139, 140                              |
|  [04]   | A `route` row targets a process with no `port`                                           | `route`, `port`            | Document             | SHAPE:220, 319                              |
|  [05]   | A `route` row names a zone outside `account.zones`                                       | `route`, `account.zones`   | Document             | SHAPE:91, 319                               |
|  [06]   | Two routes yield one host name and path                                                  | `route`, `host`, `path`    | Document             | SHAPE:319, DESIGN:325                       |
|  [07]   | A `set` row names an app the environment's `apps` leaves out                             | `set`, `apps`              | Document             | SHAPE:139, 341                              |
|  [08]   | Two instances of one member both serve one app or named request                          | `serves`                   | Document             | SHAPE:150, DESIGN:155                       |
|  [09]   | A second instance of one member states no `serves`                                       | `serves`                   | Document             | SHAPE:150, shapes 05.4[19]                  |
|  [10]   | `serves` names an app the environment's `apps` leaves out                                | `serves`, `apps`           | Document             | SHAPE:139, 150                              |
|  [11]   | `instance(member, ...)` names a member other than the one `members` gives its category   | `instance`, `members`      | Document and catalog | SHAPE:136, 148                              |
|  [12]   | `members` names two members of one category                                              | `members`                  | Document and catalog | shapes 07[42]                               |
|  [13]   | `forms` holds two values for one category                                                | `forms`                    | Document and catalog | shapes 07[41]                               |
|  [14]   | A queue name over 47 characters, where a name a writer chooses runs to 63                | Named request, `needs` key | Document             | `research/worker-contract.md` 02, SHAPE:105 |
|  [15]   | Two derived database or role names equal in their first 63 bytes, which PostgreSQL keeps | `needs` key, app name      | Document             | SHAPE:213, DESIGN:375                       |
|  [16]   | A derived bucket name outside S3's rule: 3 to 63 lowercase letters, digits, `.`, `-`     | `needs` key, app name      | Document             | SHAPE:213, DESIGN:228                       |
|  [17]   | An extension name the catalog does not know                                              | `extensions`               | Document and catalog | DESIGN:395, 396                             |
|  [18]   | A stream request under `hosting: 'vendor'`, where a stream runs as a server alone        | `hosting`, stream          | Document and catalog | DESIGN:231, 191                             |
|  [19]   | A queue under `hosting: 'vendor'`, whose share sits on the PostgreSQL instance           | `hosting`, queue           | Document and catalog | DESIGN:230, 356                             |
|  [20]   | A `major` below the catalog's oldest kept image                                          | `major`                    | Document and catalog | DESIGN:452                                  |
|  [21]   | A `major` the catalog does not name                                                      | `major`                    | Document and catalog | DESIGN:449                                  |
|  [22]   | A `place` row or replicas on a machine where a port of the process is already published  | `place`, `port`            | Document             | DESIGN:897                                  |

- Rows [14] to [16] are cases a type or a derivation rule decides: no line states how a share's name in a server derives from `<app>.<key>`
- PostgreSQL "uses no more than NAMEDATALEN-1 bytes of an identifier", longer names "will be truncated", and NAMEDATALEN is 64 by default (<https://www.postgresql.org/docs/19/sql-syntax-lexical.html>)
- An S3 bucket name is 3 to 63 characters of lowercase letters, numbers, periods, and hyphens, and begins and ends with a letter or number (<https://docs.aws.amazon.com/AmazonS3/latest/userguide/bucketnamingrules.html>), where an id `<app>.<key>` holds a period
- `pg_upgrade` to 19 refuses CR or LF in names, beside btree_gist on `inet` or `cidr` (`research/postgres-19.md` 02[03]), and `DESIGN.md` names the second alone (DESIGN:432)

## [05]-[OUTPUT]

Every resource kind a later driver makes real, with the fields the specs give it. Drivers are those of ARCH:90-98, and a procedure reaches a plan as data (ARCH:464):

| [INDEX] | [RESOURCE]           | [DRIVER]       | [FIELDS_STATED]                                                                                                       | [SOURCE]                                |
| :-----: | :------------------- | :------------- | :-------------------------------------------------------------------------------------------------------------------- | :-------------------------------------- |
|  [01]   | Container            | `docker`       | Image by digest, command, env, volumes, keep as restart policy, health check, stop signal and timeout                 | ARCH:92, DESIGN:631-635, 681, SHAPE:353 |
|  [02]   | Container labels     | `docker`       | Project, config hash in a frozen canonical form, image digest, lifetime policy and first deadline                     | DESIGN:503, 505, 985, ARCH:101          |
|  [03]   | Ephemeral container  | `docker`       | Docker's `AutoRemove`, and a stop removes it                                                                          | DESIGN:989, 647                         |
|  [04]   | Volume               | `docker`       | Kept over a development part's session, held by a stateful instance                                                   | DESIGN:966, 273                         |
|  [05]   | Network              | `docker`       | A Docker network the containers of one machine share                                                                  | DESIGN:373, 406                         |
|  [06]   | Image build          | `docker`       | Generated Dockerfile, snapshot ref, input hash label, revision, tree id                                               | DESIGN:744, 864, 877, 878, ARCH:110     |
|  [07]   | Release of a process | `docker`       | Start beside, gate on health, switch the route, drain, stop, stop-first for a host port or a sole volume holder       | DESIGN:889-897, 1199                    |
|  [08]   | One-off container    | `docker`       | Structure diff and apply, upgrade, from the instance's image on its network                                           | DESIGN:379, 420, 431                    |
|  [09]   | Proxy configuration  | `docker`       | Files of the file provider, one route each: hostname, port, health path, access policy                                | DESIGN:298, 299, 309                    |
|  [10]   | Share                | `docker`       | Observe, create, retire inside a running server: database and roles, bucket and key, key prefix, queue                | DESIGN:265, 270, 1190                   |
|  [11]   | Machine baseline     | `machine`      | Docker Engine, Git, network join, `tend` timer, daemon units                                                          | ARCH:93, 103, DESIGN:512                |
|  [12]   | Daemon               | `supervisor`   | Every field of `DESIGN.md` section 08.3, as a property list or a unit, named `zirbana.<backend>.<environment>.<name>` | ARCH:94, DESIGN:670-679, 701            |
|  [13]   | Timer                | `supervisor`   | `tend` per host, a backup timer per stateful instance                                                                 | ARCH:109, DESIGN:426, 717               |
|  [14]   | Vendor resource      | `vendor`       | Terraform JSON per unit: rented machine, DNS record, zone, repository, secret store, hosted form, registry            | ARCH:95, 144, 150, DESIGN:325, 885      |
|  [15]   | DNS record           | `vendor`       | One per route, pointing at its machine                                                                                | DESIGN:325, 292                         |
|  [16]   | Private network join | `network`      | A machine on the account's network                                                                                    | ARCH:96                                 |
|  [17]   | Generated credential | `store`        | A part's credential, encrypted under the root key                                                                     | ARCH:129, 131                           |
|  [18]   | History entry        | `store`        | Retired marks, held majors, applied commit per unit                                                                   | ARCH:128                                |
|  [19]   | Node constraint      | Cluster, later | A node selector on a label the engine sets, under `'cluster'`                                                         | DESIGN:571, ARCH:118                    |

- A container is recreated when its config hash or image digest differs from the wanted one (DESIGN:504), and the hash input is the resolved container's fields
- Docker changes restart policy and resources in place and recreates a container for anything else (DESIGN:711)
- Containers and daemons never pass through OpenTofu (ARCH:153)
- An accessor file is written from a document alone, and an app's language needs no declaring package (ARCH:205)
- A plan names each change and each procedure as data (ARCH:82), and the planner takes observed state as a value a driver read (STANDARD:42)

## [06]-[PEERS]

How peers shape a category, a member, a form, and a registry of many members, read from source on 2026-11-24. A citation is `<repository>@<tag>:<path>:<line>`, and rows of `research/builder-review.md` section 04 and `research/rust-architecture.md` sections 03 and 04 are not repeated.

### [06.1]-[VERSIONS]

| [INDEX] | [REPOSITORY]                                                 | [TAG]                                 | [DATE]     |
| :-----: | :----------------------------------------------------------- | :------------------------------------ | :--------- |
|  [01]   | `microsoft/aspire`                                           | `v17.0.0`, after `v13.6.5`            | 2026-11-18 |
|  [02]   | `radius-project/radius`, `radius-project/recipes`            | `v0.62.0`                             | 2026-10-27 |
|  [03]   | `radius-project/resource-types-contrib`                      | `main` at `aec2008`, no release       | 2026-11-23 |
|  [04]   | `score-spec/score-compose`                                   | `0.50.0`                              | 2026-11-14 |
|  [05]   | `score-spec/score-k8s`                                       | `0.23.0`                              | 2026-11-14 |
|  [06]   | `score-spec/spec`                                            | `0.4.1`                               | 2026-05-25 |
|  [07]   | `testcontainers/testcontainers-rs`                           | `0.28.0`                              | 2026-08-06 |
|  [08]   | `testcontainers/testcontainers-rs-modules-community`         | `v0.15.0`, on `testcontainers` 0.27.0 | 2026-02-21 |
|  [09]   | `vectordotdev/vector`                                        | `v0.62.0`                             | 2026-11-16 |
|  [10]   | `biomejs/biome`                                              | `@biomejs/biome@2.6.8`                | 2026-11-15 |
|  [11]   | `railwayapp/nixpacks`, in maintenance mode                   | `v1.41.0`                             | 2025-10-24 |
|  [12]   | `railwayapp/railpack`, which nixpacks names as its successor | `v0.43.1`                             | 2026-11-23 |
|  [13]   | `apache/opendal`                                             | `v0.59.5`                             | 2026-10-18 |

### [06.2]-[ASPIRE]

| [INDEX] | [CONCERN]                | [MECHANISM]                                                                                                             | [CITATION]                                                                                                                        |
| :-----: | :----------------------- | :---------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Resource                 | `IResource` holds `Name` and `Annotations`, and every setting is an annotation on it                                    | `src/Aspire.Hosting/ApplicationModel/IResource.cs:9-20`, `IResourceAnnotation.cs:9-11`                                            |
|  [02]   | Connection               | `IResourceWithConnectionString`: `ConnectionStringExpression`, a `ReferenceExpression`, and `GetConnectionProperties()` | `.../IResourceWithConnectionString.cs:29, 34, 44`                                                                                 |
|  [03]   | Image pin                | `ContainerImageAnnotation` of `Registry`, `Image`, `Tag`, `SHA256`, where a tag and a digest exclude each other         | `.../ContainerImageAnnotation.cs:20-60`                                                                                           |
|  [04]   | Readiness                | `HealthCheckAnnotation` holds a key, and the check is registered apart                                                  | `.../HealthCheckAnnotation.cs:13-18`                                                                                              |
|  [05]   | Property names           | `Host`, `Port`, `Uri`, `Username`, `Password`, `Key`, `Database`, `JdbcConnectionString`, PascalCase                    | `docs/specs/connection-properties.md:7-8, 62-88`                                                                                  |
|  [06]   | Variable names           | `{NAME}_{KEY}` upper-cased, a name outside `^[a-zA-Z_][a-zA-Z0-9_]*$` encoded with `_`                                  | `src/Aspire.Hosting/ResourceBuilderExtensions.cs:1403-1416, 1464-1466`, `src/Shared/EnvironmentVariableNameEncoder.cs:13-43`      |
|  [07]   | Child resource           | A database merges its server's properties and overlays its own, later keys winning                                      | `ConnectionPropertiesExtensions.cs:20-32`                                                                                         |
|  [08]   | PostgreSQL server        | `postgres:18.6` by tag, port 5432, SCRAM, a generated password parameter                                                | `src/Aspire.Hosting.PostgreSQL/PostgresContainerImageTags.cs:9-15`, `PostgresBuilderExtensions.cs:50-59, 114-124`                 |
|  [09]   | PostgreSQL share         | A database is a child resource with no container, made by `CREATE DATABASE` on the server's ready event, 42P04 ignored  | `PostgresDatabaseResource.cs:20-21`, `PostgresBuilderExtensions.cs:75-99, 804-849`                                                |
|  [10]   | PostgreSQL properties    | Server: `Host`, `Port`, `Username`, `Password`, `Uri`, `JdbcConnectionString`. A database adds `DatabaseName`           | `PostgresServerResource.cs:172-180`, `PostgresDatabaseResource.cs:74-79`                                                          |
|  [11]   | PostgreSQL readiness     | A health check opening the server's connection on database `postgres`                                                   | `PostgresBuilderExtensions.cs:101-111, 125`                                                                                       |
|  [12]   | Valkey                   | `valkey/valkey:9.2` by tag, `--requirepass`, `WithPersistence` as `--save`, volume `/data`                              | `src/Aspire.Hosting.Valkey/ValkeyContainerImageTags.cs:9-15`, `ValkeyBuilderExtensions.cs:152-184, 261-275, 339-354`              |
|  [13]   | Valkey properties        | `Host`, `Port`, `Password` when set, `Uri` as `valkey://[:pw@]h:p`                                                      | `ValkeyResource.cs:85-115`                                                                                                        |
|  [14]   | Hosted against container | A hosted resource holds an optional inner container resource, and `RunAsContainer` swaps it in run mode alone           | `src/Aspire.Hosting.Azure.PostgreSQL/AzurePostgresFlexibleServerResource.cs:69-72, 168-169`, `AzurePostgresExtensions.cs:220-265` |
|  [15]   | Hosted properties        | Branch on `IsContainer`: hosted gives `Host`, `Port`, `Uri`, `JdbcConnectionString`, and `Username` when set            | `AzurePostgresFlexibleServerResource.cs:293-310`                                                                                  |
|  [16]   | Obsolete                 | Republishing a container resource as hosted, and `PublishAsConnectionString`                                            | `AzurePostgresExtensions.cs:101-111`, `ParameterResourceBuilderExtensions.cs:403-405`                                             |
|  [17]   | Object storage, proxy    | No S3 hosting project in the tree, and YARP has no connection properties                                                | `git ls-tree` of `v17.0.0` for `minio`, `seaweed`, `s3`, `src/Aspire.Hosting.Yarp/YarpResource.cs:12`                             |

### [06.3]-[RADIUS_AND_SCORE]

| [INDEX] | [CONCERN]              | [PEER] | [MECHANISM]                                                                                                                                | [CITATION]                                                                                                  |
| :-----: | :--------------------- | :----- | :----------------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------- |
|  [01]   | Form input             | Radius | One parameter `context`: `resource` with `name`, `id`, `type`, `properties`, `connections`, then `application`, `environment`, `runtime`   | `radius@v0.62.0:pkg/recipes/recipecontext/types.go:25, 35-75`, `pkg/recipes/types.go:28-66`                 |
|  [02]   | Form output            | Radius | One output `result` of `resources` (ids for cleanup), `values`, `secrets`, `status`, decoded with unknown fields refused                   | `pkg/recipes/types.go:117-138, 184-187`                                                                     |
|  [03]   | Registration, older    | Radius | Environment `recipes` keyed by resource type, then recipe name, each `templateKind`, `templatePath`, `parameters`                          | `typespec/Applications.Core/environments.tsp:68, 166-190`                                                   |
|  [04]   | Registration, newer    | Radius | Recipe packs keyed by resource type alone, one recipe per type named `"default"`, first pack in list order wins                            | `typespec/Radius.Core/recipePacks.tsp:144-163`, `pkg/recipes/configloader/environment.go:390-393, 465-473`  |
|  [05]   | Two forms for one type | Radius | An environment listing two packs with one type is refused with HTTP 409                                                                    | `pkg/corerp/frontend/controller/environments/v20250801preview/createorupdateenvironment.go:186-191`         |
|  [06]   | Parameter order        | Radius | Pack parameters, then environment `recipeParameters`, then the resource's own, the resource winning                                        | `environment.go:504-519`, `pkg/recipes/util/merge.go:23-34`, `pkg/recipes/terraform/config/config.go:44-46` |
|  [07]   | Variables              | Radius | `CONNECTION_<CONN>_<KEY>` upper-cased, through a Kubernetes Secret reference                                                               | `pkg/corerp/renderers/container/render.go:747-760`                                                          |
|  [08]   | Redis outputs          | Radius | `host`, `port`, `username`, `tls`, with `connectionString`, `password`, `url` as secrets                                                   | `typespec/Applications.Datastores/redisCaches.tsp:54-82`                                                    |
|  [09]   | PostgreSQL type        | Radius | `Radius.Data/postgreSqlDatabases` takes `size`, `username`, `password`, `database`, `extensions`, and outputs `host`, `port`               | `resource-types-contrib@aec2008:Data/postgreSqlDatabases/postgreSqlDatabases.yaml:68-121`                   |
|  [10]   | Request identity       | Score  | `type`, optional `class` and `id`, where one type, class, and id is one resource across workloads, UID `type.class#id`                     | `spec@0.4.1:score-v1b1.json:132, 139, 146`, `score-go@v1.23.0:framework/resource_uid.go:26-35`              |
|  [11]   | Placeholders           | Score  | `${resources.<name>.<path>}` resolved from the workload's resource outputs, `$$` escaping                                                  | `score-go@v1.23.0:framework/substitution.go:27, 150-191`                                                    |
|  [12]   | Provisioner fields     | Score  | `uri`, `type`, `class`, `id`, `init`, `state`, `shared`, `outputs`, `files`, `volumes`, `services`, `supported_params`, `expected_outputs` | `score-compose@0.50.0:internal/provisioners/templateprov/template.go:40-85`                                 |
|  [13]   | Render order           | Score  | `init`, `state`, `shared`, `outputs`, then files and services, each seeing the one before                                                  | `template.go:211-288`                                                                                       |
|  [14]   | Matching               | Score  | Type, then class and id where set, first match in list order, and a changed provisioner for a provisioned resource refused                 | `template.go:143-152`, `internal/provisioners/core.go:325-334`                                              |
|  [15]   | Default order          | Score  | Defaults written as `zz-default.provisioners.yaml`, read last by file name, and any earlier file overrides                                 | `internal/command/init.go:225`, `internal/provisioners/loader/load.go:39, 86-106`                           |
|  [16]   | Shared instance        | Score  | One `shared` key per instance (`default-provisioners-postgres-instance`), the first writer fixing it                                       | `internal/command/default.provisioners.yaml:121-217`                                                        |
|  [17]   | PostgreSQL outputs     | Score  | `host`, `port`, `name`, `database`, `username`, `password`, from `postgres:17-alpine`, a `-init` service running idempotent SQL            | `default.provisioners.yaml:121-217`                                                                         |
|  [18]   | Other outputs          | Score  | `redis`: `host`, `port`, `username`, `password`. `s3`: `bucket`, `access_key_id`, `secret_key`, `endpoint`, `region`. `route`: none        | `default.provisioners.yaml:58-118, 283-382, 495-599`                                                        |
|  [19]   | Route                  | Score  | A shared `hosts` map of host, path, and target, rendered to one generated nginx file                                                       | `default.provisioners.yaml:495-599`                                                                         |
|  [20]   | Secret outputs         | Score  | A secret output is a reference string, and a placeholder of one reference alone becomes `valueFrom.secretKeyRef`                           | `score-k8s@0.23.0:internal/secrets.go:25-32`, `internal/convert/container_variables.go:45-85`               |
|  [21]   | Cluster form           | Score  | PostgreSQL and Redis as a Secret, a StatefulSet, and a Service, a route as an `HTTPRoute`                                                  | `score-k8s@0.23.0:internal/provisioners/default/zz-default.provisioners.yaml:140-343, 494-640`              |

### [06.4]-[MEMBERS_AS_DATA]

| [INDEX] | [PEER]         | [MEMBER_DECLARES_AS_DATA]                                                                  | [AS_CODE]                                                | [REGISTRY]                                                                       | [CITATION]                                                                                                                                           |
| :-----: | :------------- | :----------------------------------------------------------------------------------------- | :------------------------------------------------------- | :------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | testcontainers | `name`, `tag`, `ready_conditions` required, `env_vars`, `mounts`, `cmd`, `expose_ports`    | `exec_after_start`, `exec_before_ready`                  | One empty Cargo feature and one `cfg`-gated `mod` per module                     | `testcontainers-rs@0.28.0:testcontainers/src/core/image.rs:36-109`, modules `Cargo.toml:43-69`, `lib.rs:84-201`                                      |
|  [02]   | testcontainers | `WaitFor`: `Nothing`, `Log`, `Duration`, `Healthcheck`, `Http`, `Exit`                     | None                                                     | None                                                                             | `core/wait/mod.rs:29-44`                                                                                                                             |
|  [03]   | Vector         | A serde config struct whose doc comments become schema, `GenerateConfig`, `input()`        | Pure `validate` to a typed value, then effectful `build` | `typetag` for decode and `inventory` for schema, one feature per member, no enum | `vector@v0.62.0:src/config/sink.rs:267-315`, `src/config/sink_validated.rs:63-162`, `lib/vector-config-macros/src/configurable_component.rs:122-146` |
|  [04]   | Vector         | Code shared by two members in `src/kafka.rs`, flattened into both configs                  | None                                                     | Gated on either member's feature                                                 | `src/lib.rs:77-78`, `src/sources/kafka.rs:231-232`, `src/sinks/kafka/config.rs:76-77`                                                                |
|  [05]   | Biome          | `RuleMetadata`: version, name, language, recommended, fix kind, sources, severity, domains | `run`, `diagnostic`, `action` of the `Rule` trait        | A proc macro reads each group folder at compile time, xtask writes the rest      | `biome@2.6.8:crates/biome_analyze/src/rule.rs:28-54, 1359-1523`, `crates/biome_analyze_macros/src/group_macro.rs:67-163`                             |
|  [06]   | Biome          | Options per rule in its own crate under a fixed name, deriving `JsonSchema`                | None                                                     | Configuration types and schema generated from the registry                       | `crates/biome_rule_options/src/no_double_equals.rs`, `xtask/codegen/src/generate_configuration.rs:383-424`                                           |
|  [07]   | nixpacks       | `BuildPlan` of phases and a start phase, as serde data                                     | `detect` and `get_build_plan` per provider               | A hand-written static list of 23 providers, first detection wins                 | `nixpacks@v1.41.0:src/providers/mod.rs:29-56`, `src/lib.rs:53-79`, `src/nixpacks/plan/generator.rs:108-121`                                          |
|  [08]   | Railpack       | A version pin as a package constant, overridden from a project file or a variable          | `Plan` mutates a generation context                      | A static ordered slice of 15 providers                                           | `railpack@v0.43.1:core/providers/provider.go:25-62`, `core/providers/golang/golang.go:13, 33-51, 176-184`                                            |
|  [09]   | OpenDAL        | A serde config per service, `#[non_exhaustive]`, every field optional                      | `Builder::build`                                         | One crate per service, a feature each, a registry keyed by scheme                | `opendal@v0.59.5:core/core/src/types/builder.rs:51-115`, `core/services/postgresql/src/config.rs:25-50`, `core/src/lib.rs:69, 207-208`               |

- Aspire, Radius, and Score each give PostgreSQL a server and a database share, and each names the properties apart: Aspire `Username` and `DatabaseName`, Radius `username` and `database`, Score `username`, `name`, and `database`
- testcontainers forms an image reference as `{name}:{tag}` with no digest member (`testcontainers-rs@0.28.0:testcontainers/src/core/containers/request.rs:183-191`)
- No peer read pins its PostgreSQL or Valkey image by digest: Aspire, Radius, Score, and testcontainers pin by tag
- No peer read holds a SeaweedFS or a Traefik module, and testcontainers-modules holds `minio` and `rustfs`

## [07]-[GAPS]

What the specs leave unstated that a type or a function of phase [04] must decide. Rows of `shapes` 07 are not repeated.

| [INDEX] | [GAP]                                                                                                                      | [TOUCHED_AT]                   |
| :-----: | :------------------------------------------------------------------------------------------------------------------------- | :----------------------------- |
|  [01]   | Names and methods of the traits of procedures, and what one step of a procedure is                                         | ARCH:117, 462, 503             |
|  [02]   | Whether readiness, share kind, property vocabulary, and forms are data or procedure                                        | DESIGN:258-264, ARCH:502, 503  |
|  [03]   | Readiness check of PostgreSQL, Valkey, and SeaweedFS                                                                       | DESIGN:264                     |
|  [04]   | Backup path of Valkey, SeaweedFS, and Traefik's ACME volume                                                                | DESIGN:280, 320                |
|  [05]   | Property names of a cache and of object storage beyond `BUCKET`                                                            | DESIGN:347, SHAPE:405          |
|  [06]   | How a database, role, bucket, key prefix, queue, or stream name derives from `<app>.<key>` or a named request              | SHAPE:213, 214, DESIGN:156     |
|  [07]   | Which role `USER` and `PASSWORD` name, where a share has a migrator and a runtime role                                     | DESIGN:375, SHAPE:409          |
|  [08]   | How `HOST` is written: a container name on a Docker network, or the private network address of another machine             | DESIGN:373, 525                |
|  [09]   | How a value known only at apply (a generated password, a private address) appears in what the resolver returns             | ARCH:129, DESIGN:497           |
|  [10]   | The key of a derived instance: a member, or a category and a member, where Valkey is one member of two categories          | DESIGN:153, 359                |
|  [11]   | Which PostgreSQL instance holds the queue when two exist, and whether a queue request alone derives a PostgreSQL instance  | DESIGN:356, SHAPE:150          |
|  [12]   | Whether a PostgreSQL instance's image is built per instance from its extension union, against one pinned digest per member | DESIGN:371, 393, 394, 444      |
|  [13]   | Whether PgBouncer runs in the instance's container or a second container from its image                                    | DESIGN:374, 389, ARCH:172      |
|  [14]   | Cache memory limit and eviction values, and how a cache credential is limited to its key prefix                            | DESIGN:345, 347                |
|  [15]   | Whether a machine with no routed process runs a Traefik instance                                                           | DESIGN:292, 518                |
|  [16]   | The host name of a derived route: the zone's apex or a label under it                                                      | SHAPE:320, DESIGN:296          |
|  [17]   | How a vendor form value maps to the category it serves, and whether it binds the default or the chosen member              | SHAPE:121, DESIGN:185          |
|  [18]   | How the operating system of `local` reaches the resolver, which reads no variable                                          | DESIGN:597, 598, STANDARD:41   |
|  [19]   | Whether unit grouping is built in phase [04]                                                                               | ARCH:74, STANDARD:142          |
|  [20]   | Units of a declared container, a daemon, a route, a share, a proxy instance, and `local`                                   | DESIGN:959-967                 |
|  [21]   | Whether `local` derives instances, and in which lifetime, where `up` starts development parts                              | SHAPE:146, 713, DESIGN:966     |
|  [22]   | How many replicas run where `place` rows name fewer machines than `replicas`                                               | SHAPE:313, DESIGN:543          |
|  [23]   | Option names of Traefik's read timeout and load balancing                                                                  | DESIGN:303, 322                |
|  [24]   | Which option of which member holds which form annotation, while every member has one form                                  | ARCH:504, DESIGN:197           |
|  [25]   | How a value of `keep` reaches a self-hosted part instance, where `instance` draws no `keep`                                | DESIGN:106, 659, shapes 07[09] |
|  [26]   | Whether the member interface states a member's scheduling reach and its machine count as data                              | DESIGN:281                     |

## [08]-[CONTRADICTIONS]

Each row quotes both sides. Where a row can be read without conflict, its reading is given with the lines that support it.

| [INDEX] | [SUBJECT]                        | [ONE_SIDE]                                                                                                                             | [OTHER_SIDE]                                                                                                                             | [READINGS]                                                                                                                       |
| :-----: | :------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Sole form under `'vendor'`       | DESIGN:187: "Sole form of a member that has one, where `hosting` has no effect"                                                        | DESIGN:191: "A category that no vendor of a backend offers under `hosting: 'vendor'` is refused at planning by name"                     | Rule [03] binds embedded members and the queue share alone, or every first member, which has one form, takes it under `'vendor'` |
|  [02]   | PostgreSQL's major               | DESIGN:370, 371: "Major 19 at its release candidate", "tag `19rc2`", and BRIEF:197, 247                                                | PostgreSQL 19 released on 2026-11-19, and `postgres:19.0` exists on Docker Hub, section 02.7                                             | The catalog names `19.0`, as BRIEF:193 states newest, or the decision text stays until phase [06] (STANDARD:180)                 |
|  [03]   | One pin per member               | DESIGN:261: "One pin file per member, by digest"                                                                                       | DESIGN:359: "Valkey is a member of two categories, cache and stream, with one image pin"                                                 | ARCH:407 keeps one module both members read, and "member" means a product                                                        |
|  [04]   | Where vocabulary sits            | DESIGN:259: a category states "Outputs every member of it emits", and SHAPE:409                                                        | ARCH:196: the description states "the outputs a member gives an accessor"                                                                | Each member gives its category's list, or a member adds outputs                                                                  |
|  [05]   | Readiness's kind                 | DESIGN:264: a form states "Readiness", beside resources                                                                                | ARCH:502, 503 list options, pins, and resources as data, and four procedures, without readiness                                          | Readiness is data like `keep.ready` (DESIGN:634), or a procedure                                                                 |
|  [06]   | Traits before a consumer         | ARCH:503: "a form writes each as code against the traits of `types`", and STANDARD:159 lands the member interface first in phase [04]  | STANDARD:35: "A type enters with the consumer that reads it", and `executor` reads procedures from phase [06] (STANDARD:144)             | Phase [04] states data alone, or the traits enter with forms before any caller                                                   |
|  [07]   | Catalog file layout              | STANDARD:46 and BRIEF:274: "A catalog member is one file until its second form"                                                        | `crates/catalog/src/lib.rs:1` and `crates/catalog/Cargo.toml:5`: "one folder per member, one file per form"                              | The code doc predates decision [66], and the files on disk follow STANDARD:46                                                    |
|  [08]   | Stage of a refusal               | ARCH:80: Resolve holds "refusal of an option a form lacks", and SHAPE:645 draws it off resolve                                         | DESIGN:196: "Options a form lacks fail planning", and STANDARD:142 lists refusals in phase [04]                                          | "At planning" names the command `plan`, which runs resolve, and both hold                                                        |
|  [09]   | Derived instance per environment | DESIGN:153: "a first request for a member in an environment creates one shared instance there"                                         | DESIGN:292: "each machine runs one instance" of the reverse proxy                                                                        | The reverse proxy is asked by the environment (DESIGN:232), and rule DESIGN:153 binds app requests alone                         |
|  [10]   | Instance lifetime                | DESIGN:963: a part instance is "Stable", with "One per environment" as unit                                                            | DESIGN:966: a development part is an "Ephemeral container, kept volume" of no unit, and DESIGN:957 "One catalog member serves every row" | Lifetime follows the act (`up` against apply), and `local` holds development parts                                               |
|  [11]   | Versions of tools                | DESIGN:1352: pgmq `v1.13.1`, DESIGN:418: pgschema 1.14.1, DESIGN:1363: pgBackRest `2.60.0`, ARCH:533: Traefik `rc.3`                   | Section 02.7: pgmq `v1.13.2`, pgschema `v1.15.0`, pgBackRest `2.60.1`, Traefik `v3.8.0`                                                  | Each line was true when read, and newest only (BRIEF:191-200) moves each                                                         |
|  [12]   | A form for `local`               | DESIGN:547: "`local` is `'machine'` on a developer computer"                                                                           | SHAPE:232, 262: `local` takes `docker`, `containers`, `daemons`, with no `hosting`, `forms`, or `members` drawn                          | `local` always takes `machine` forms of catalog defaults, or it takes an environment's choices (shapes 07[11])                   |
|  [13]   | Aspire as the model              | DESIGN:207: the vocabulary is "modelled on Aspire's connection properties", and DESIGN:208 names `USER`, `DATABASE`, `URL`, `POOL_URL` | Section 06.2: Aspire names `Username`, `Uri`, and `DatabaseName` in code against `Database` in its own spec, and has no pooled property  | The model is Aspire's form of one fixed list per resource, and its names are not taken                                           |

## [09]-[UNVERIFIED]

- Unverified: whether PGDG's `trixie-pgdg` holds `postgresql-19` 19.0 and each confirmed extension for it, settled by reading <https://apt.postgresql.org/pub/repos/apt/dists/trixie-pgdg/Release> and its package lists
- Unverified: whether pgmq `v1.13.2`, pgschema `v1.15.0`, pgBackRest `2.60.1`, and PgBouncer `1.26.1` run on PostgreSQL 19.0, settled by trial [10] of `ARCHITECTURE.md` section 09
- Unverified: what pgschema `v2.0.0` changes, settled by its release notes and diff against `v1.15.0`
- Unverified: whether SeaweedFS's `weed mini` or `weed server -s3` is the form a single-machine member runs, where `weed mini` names "small/dev use cases", settled by SeaweedFS's production guidance
- Unverified: S3 credentials per bucket in SeaweedFS, settled by reading its `s3` identity configuration at `4.55`
- Unverified: how a Valkey ACL user is limited to a key prefix, settled by reading Valkey 9.2's ACL key patterns
- Unverified: whether CommunityToolkit for Aspire holds an S3 or MinIO resource, settled by reading `CommunityToolkit/Aspire`
- Unverified: whether Radius's local-dev PostgreSQL recipe is registered in its default environment, settled by `local-dev/README.md` of `radius-project/recipes` or `rad init`
- Unverified: whether score-compose's `util.PatchMap` deletes a key set to null in `shared`, settled by reading `internal/util` at `0.50.0`
- Unverified: whether a testcontainers tag string holding `@sha256:` pulls by digest, settled by one live pull
- Unverified: whether Biome's `categories.rs` is written by its scaffolder alone or also by hand, settled by reading the other xtask writers of that path
- Unverified: Gateway API version of Traefik `v3.8.0`'s Kubernetes Gateway provider, settled by its release notes
- `DESIGN.md` sections 14, 15, and 17 were read for sources alone, and `BRIEF.md` sections 01 to 03 and 06 to 08 for context alone
