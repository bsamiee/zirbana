# [CATALOG]

Categories a request names, the members filling each, the forms each member takes in one place, and how a share is spelled and reconciled inside a running member.

## [01]-[CATEGORIES]

Every category holds members the engine integrates, each a choice a consumer can set, and one member is the default a bare request takes. Anything outside the catalog is a container or a composed part.

Categories divide by who asks for them: an app requests a share of some, and an environment or the backend holds the others for every app:

| [INDEX] | [CATEGORY]            | [ASKED_BY]  | [DEFAULT]                   | [OTHERS] | [SHARE]                         | [RUNS_AS]         |
| :-----: | :-------------------- | :---------- | :-------------------------- | :------- | :------------------------------ | :---------------- |
|  [01]   | Relational database   | App         | PostgreSQL                  | None     | Database and roles              | Server or vendor  |
|  [02]   | Search index          | App         | PostgreSQL, `pg_textsearch` | None     | BM25 index in its database      | Share of a server |
|  [03]   | Vector index          | App         | PostgreSQL, `vector`        | None     | Vector index in its database    | Share of a server |
|  [04]   | Embedded database     | App         | SQLite                      | None     | File on a volume                | Library in app    |
|  [05]   | Embedded analytics    | App         | DuckDB over DuckLake        | None     | Catalog database, bucket prefix | Library in app    |
|  [06]   | Analytical database   | App         | ClickHouse                  | None     | Database and user               | Server or vendor  |
|  [07]   | Time series           | App         | ClickHouse                  | None     | Table of its database           | Share of a server |
|  [08]   | Object storage        | App         | SeaweedFS                   | RustFS   | Bucket and key                  | Server or vendor  |
|  [09]   | Cache                 | App         | Valkey                      | None     | Key prefix                      | Server or vendor  |
|  [10]   | Key-value store       | App         | Valkey                      | None     | Server per request              | Server            |
|  [11]   | Queue                 | App         | PostgreSQL                  | None     | Queue                           | Share of a server |
|  [12]   | Stream                | App         | PostgreSQL                  | None     | Stream                          | Share of a server |
|  [13]   | Identity              | App         | Zitadel                     | None     | Project and clients per app     | Server            |
|  [14]   | Mail                  | App         | Mailpit, which captures     | Stalwart | Send queue and address          | Server or vendor  |
|  [15]   | Feature flags         | App         | `flagd`                     | None     | Flags over OFREP                | Server            |
|  [16]   | Authorization         | App         | OpenFGA                     | None     | Store per request               | Server            |
|  [17]   | API gateway           | App         | Engine's gateway            | None     | Keys an app issues              | Server            |
|  [18]   | Models                | App         | Engine's gateway            | None     | Key of its own per app          | Server            |
|  [19]   | Device ingress        | App         | Eclipse Mosquitto           | None     | Backend client per request      | Server            |
|  [20]   | Reverse proxy and TLS | Environment | Traefik                     | Nginx    | Route per app                   | Server or vendor  |
|  [21]   | Telemetry             | Environment | Victoria store per signal   | None     | Endpoint per machine            | Server or vendor  |
|  [22]   | Backup                | Environment | Object storage              | None     | Path per instance               | Vendor or machine |
|  [23]   | Secrets               | Backend     | Secret store                | None     | Named values                    | Vendor            |
|  [24]   | DNS                   | Environment | Zone                        | None     | Records per route               | Vendor            |
|  [25]   | Edge                  | Environment | Records per machine         | None     | Host per route                  | Records or vendor |

Requests naming each category:
- Relational database is `postgres({...})`, search index and vector index are `pg_textsearch` and `vector` in its `extensions`
- Analytical database is `clickhouse({...})`, and a time series is a table its `structure` states or a stream its `streams` moves
- Object storage is `bucket(...)`, cache `cache()`, key-value store `kv()`, queue `queue(...)` and `receive(...)`, stream `stream(...)`
- Identity is `identity(...)`, authorization `authorization(...)`, mail `mail(...)`, and feature flags `flags()`
- API gateway is `keys(...)`, models `models([...])`, and device ingress `mqtt()`
- Embedded analytics takes a `postgres()` and a `bucket()` request of its app, whose values app code passes to DuckLake
- Embedded database takes a volume of its app and no share, its file opened by the app's own process

Categories BRIEF names that a value of another kind serves, with no member of the catalog:

| [INDEX] | [CATEGORY]     | [SERVED_BY]                                                       |
| :-----: | :------------- | :---------------------------------------------------------------- |
|  [01]   | Sandboxes      | Container with an expiring lifetime, `zirbana sandbox`            |
|  [02]   | Audit logs     | Environment's append-only audit log, which no row states          |
|  [03]   | Change capture | Logical replication slot and publication of a PostgreSQL instance |

Products that raise a category question sit as follows:
- PostgreSQL is its category's sole member, and a document store is a category of its own, empty until an app requests one
- Search index and vector index are categories PostgreSQL fills inside the requesting app's own database, each by one extension
- Each such index stays transactional with the rows it covers and shares their backup, restore, and move, which no store apart holds
- Kept key-value data is a category apart from cache, since one Valkey server holds one eviction policy and one memory limit
- Mail is a private queue its app sends through and the relay submits, so no app holds a mail credential
- DuckDB belongs beside SQLite, never beside PostgreSQL or ClickHouse: it runs inside its host process and serves analytical queries
- ClickHouse is a server for analytical queries an app requests, and stores no telemetry
- Time series is a table of ClickHouse, ordered by series and time, compressed by its time-series codecs, and expired by `TTL`
- Telemetry is VictoriaMetrics, VictoriaLogs, and VictoriaTraces with vmalert its evaluator, reached through each machine's Collector over OTLP
- Backup is no app request: each form of a stateful member states how it backs up, and `backup` of an environment states where
- Domains, DNS, and machines are infrastructure that parts and apps stand on

Defaults follow one rule:
- Every category names its default member, so a bare request is always valid, and no default waits on a measurement
- Each part is complete by default, its version, ports, privileges, backup, and telemetry set by its member
- Defaults change by one edited line of the catalog, and no app or environment row changes with them
- Consumers select only by naming another member under `members` or another form under `forms`, and a category left unnamed takes its default

## [02]-[LEVELS]

Categories, members, and forms each state their own part of one interface, and each level owns what varies with it:

| [INDEX] | [LEVEL]  | [STATES]           | [MEANING]                                                                            |
| :-----: | :------- | :----------------- | :----------------------------------------------------------------------------------- |
|  [01]   | Category | Share kind         | What one app receives: a database and roles, a bucket and a key                      |
|  [02]   | Category | List of properties | Outputs every member of it emits, each an environment variable of an app             |
|  [03]   | Category | Spelling rule      | Character that stands for `.`, length limit, and refused endings of a share's name   |
|  [04]   | Category | Reach              | Direct, or through its environment's reverse proxy                                   |
|  [05]   | Member   | Options            | Fields a consumer can set, each marked by the forms that hold it                     |
|  [06]   | Member   | Image pin          | One typed constant by digest in its member module, which `cargo xtask bump` rewrites |
|  [07]   | Member   | Forms              | One per value that selects it: `machine`, `cluster`, or a vendor's form value        |
|  [08]   | Form     | Resources          | Containers, volumes, files, cluster objects, or vendor resources one instance needs  |
|  [09]   | Form     | Readiness          | `ready` value, one shape for a part and for a container                              |
|  [10]   | Form     | Share procedure    | Observe, create, and retire inside a running server                                  |
|  [11]   | Form     | Backup and restore | How its data is copied out and brought back                                          |
|  [12]   | Form     | Upgrade            | How a new release is taken, and how stored data is converted                         |

- Each level is data of `document`, whose member modules state each category's default member, limit, `.` character, endings, properties, and reach
- Resolution in `plan` reads that data, and `document` names no member outside its member modules
- Backup, restore, and upgrade belong to a form, never to a member, since a vendor database has no exec and an operator runs its own upgrade
- Each is a typed operation of its form's contract in `plan`, carried out by the system crate serving that form
- `machine` form of a member is its image in a container with a volume
- `cluster` form of a member is that image as a StatefulSet with a volume claim, where exec and copy still work, as score-k8s runs them
- Operator forms (CloudNativePG for PostgreSQL) are another form of their member, selected as any form is
- Embedded members have no instance: each states its storage, a path output, and its backup alone
- Each member states which values of `scheduling` it has a form for, and whether it runs on one machine, many, or both

Members enter a category by one rule, which keeps each default replaceable:
- Each category holds one default and any count of other members, each written once against its category's interface
- Members enter with an open license, a release within the past year, their category's common interface, and a stated backup path
- Members whose repository is archived leave their category
- Consumers add a part the catalog lacks by composing it from containers, its outputs stated as named output kinds, as data
- Composed parts hold none of the upgrade and backup logic of the catalog's own members

Versions of a member:
- Members of a part that stores data hold their major per instance, and a writer raises it by `major` of that instance
- Each member states its major's unit: PostgreSQL's major release, Valkey's, SeaweedFS's, RustFS's, and ClickHouse's release year
- Cache holds no major, since its server keeps nothing a release of another major cannot rebuild
- Each member states whether a raised major converts stored data, or loads it as written

## [03]-[FORMS]

- Category or slot each form value serves, and its credential, are data of that vendor's module, and each member value's of its member module
- `forms` has no default, and a category it leaves unnamed takes its member's self-hosted form
- Resolution refuses a second form or a second member of one category or slot in one `forms` or `members`, naming that category or slot
- Resolution refuses a form or member whose category neither the backend's vendors nor the catalog serve
- Instances a machine would run whose member holds no machine form of their category are refused at planning, naming the member
- Vendor forms serve one category under that category's interface in place of its member, so any vendor service speaking its protocol fits
- Options of the member that a form lacks are refused at planning, naming the part, the option, the form, and the vendors that hold it
- Self-hosted forms hold every option a member integrates, and a hosted form holds its vendor's service alone, passing no raw vendor API field
- Hosted forms ignore `scheduling`
- Hosted forms take `major` of their instance and serve it where their vendor serves that major, refusing another naming the majors it serves

Hosted forms are capability matrix rows, and a category has a hosted form where a matrix vendor serves its contract:

| [INDEX] | [CATEGORY]          | [HOSTED_FORM]                | [CONTRACT]                                                              |
| :-----: | :------------------ | :--------------------------- | :---------------------------------------------------------------------- |
|  [01]   | Relational database | `neon.postgres()`            | Neon project per instance, databases and roles by its API, its pooler   |
|  [02]   | Search index        | Relational form's            | Its vendor holding `pg_textsearch`, which Neon does not                 |
|  [03]   | Vector index        | Relational form's            | Its vendor holding `vector`, which Neon holds at 0.8.7 on 19            |
|  [04]   | Analytical database | ClickHouse Cloud             | Service per instance, databases and users by SQL                        |
|  [05]   | Time series         | Analytical form's            | Tables of its service                                                   |
|  [06]   | Cache               | `aiven.cache()`              | Aiven for Valkey, evicting by `allkeys-lru`, persisting nothing         |
|  [07]   | Key-value store     | None                         | Refused by name, with the vendor facts that refuse it                   |
|  [08]   | Queue, stream       | Relational form's            | Work schema as SQL in its databases                                     |
|  [09]   | Object storage      | `cloudflare.r2()`            | R2 buckets with conditional writes, options through Cloudflare's API    |
|  [10]   | Backup bucket       | `backblaze.b2(bucket)` or R2 | B2 holds a `backup` bucket alone                                        |
|  [11]   | Embedded members    | None                         | Library inside its app, its data on its app's volume or in its lake     |
|  [12]   | Edge                | `cloudflare.tunnel()`        | Tunnel per environment, a connector beside each proxy, a CNAME per host |

- Refusals hold only where no matrix vendor serves a category's contract, and each names that fact
- ClickHouse Cloud's vendor module takes a name apart from the request `clickhouse`, since Python resolves `zirbana.clickhouse` to one attribute

Hosted objects that hold no mark take their ownership claim by one rule:
- Neon projects and R2 buckets hold no tag, label, or description, so neither carries an ownership mark
- Each takes a name derived from the vendor account, the backend, the environment, and the instance or share, cut to its vendor's limit
- That name is the claim: the unit's last-applied record holds it with the physical identity its `Create` returned
- R2 enforces it, a bucket's name being unique in its account and jurisdiction, and Neon does not, a project's name being free text
- Plans read every object of the derived name: one the record holds is the instance, and one a `Request` with no `Outcome` names is taken by `Import`
- Objects of the derived name that no record and no pending `Request` holds are refused by name, and taking one in is an `Import` a person states
- Neon projects of one derived name past one are refused by name, listing each, since no vendor rule keeps them single

Stores' credentials a vendor returns at create alone, with no idempotency key, are Cloudflare account tokens, AWS IAM access keys, Cloud Storage HMAC keys, B2 application keys, and ClickHouse Cloud passwords:
- Each is sealed by the `Create` that returns it, and a lost one leaves its operation `Unresolved`
- Next plans list each by its derived name and plan the unrecorded match's `Delete`, then a new `Create`, each of cause `Pending`, applied by a person
- ClickHouse Cloud passwords are set again in place by `instancePasswordUpdate`, since their service holds them and no delete applies

## [04]-[SHARES]

- Unnamed requests are private to their app, and their owner text is `<app>.<key>` (`portfolio.db`)
- Named requests belong to the backend with their name as owner text, and a second app shares one by passing that same value
- Identity of a shared thing survives in a document that way, and a request takes a name only to be shared, as `queue('uploads')` and `bucket('images')` do
- Shares are identified by their owner text, which is unique since a name holds no `.`, and how a member spells it enters with its form
- Shares are resources of the graph: each sits inside a running server, drifts, and holds no label, so its procedure observes, creates, and retires it
- Shares are made after their server passes its readiness gate
- Removing a stateful row never deletes data, so retiring a share revokes its access and keeps its data
- Deleting a database, bucket, prefix, or queue is a separate stated act, since a drop at retire loses data a removed line held
- Fixture's shares are dropped at the end of its block

Each member retires a share by its own mechanism:

| [INDEX] | [MEMBER]   | [RETIRED_BY]                                        |
| :-----: | :--------- | :-------------------------------------------------- |
|  [01]   | PostgreSQL | `ALTER ROLE … NOLOGIN`                              |
|  [02]   | ClickHouse | `ALTER USER … HOST NONE`                            |
|  [03]   | Valkey     | ACL user set `off`, then `ACL SAVE`                 |
|  [04]   | SeaweedFS  | `UpdateAccessKey` of the record's key to `Inactive` |
|  [05]   | Queue      | Grants revoked                                      |

## [05]-[SPELLING]

Inside its member a share's spelling is its owner text in lower case with each `.` written as its category's character, `_` in every category and `-` in a bucket: `portfolio.uploadQueue` is `portfolio_uploadqueue`, and bucket `portfolio-files`. A bucket name holds no `_` and no upper case, and no name or key holds a `_`, so each spelling keeps the length of its owner text, and a limit measured on owner text holds for the spelling.

- Each category's rule, its `.` character, limit, and refused endings, is data of that category in `document`, refusing what any member refuses
- Changes of member therefore refuse no share: RustFS 1.0.7 accepts `a-s3alias`, which SeaweedFS 4.55 refuses
- One function of `plan`'s resolution reads the rule, with no branch per category, and each share carries its spelling
- Spellings their category refuses, a bucket ending `-s3alias`, are `Unhonored` at `Field::Name` of their owner by `By::Spelling`
- Names hold no `--`, so a bucket's `xn--` never arises
- Owner text past its category's limit is `Unhonored` at `Field::Name` by `By::Limit`, naming the limit
- Keys of one app equal but for case are refused at check, naming the app and those keys, since lower case joins their shares

Each limit is its member's own, measured on owner text:

| [INDEX] | [SHARE]                               | [LIMIT] | [REASON]                                                                       |
| :-----: | :------------------------------------ | :-----: | :----------------------------------------------------------------------------- |
|  [01]   | Bucket                                |   63    | Bucket names are 3 to 63 characters                                            |
|  [02]   | Database                              |   57    | Migrator role `<spelling>_owner` fits 63 bytes, where PostgreSQL cuts silently |
|  [03]   | Queue or stream database              |   57    | Own database of a queue or stream keeps a database's limit                     |
|  [04]   | Sender role                           |   63    | Senders holding no PostgreSQL request take a role spelled from their owner     |
|  [05]   | Queue name, cache or key-value prefix |  None   | Queue names are a value of the work schema, which nothing cuts                 |

## [06]-[PROCEDURE]

Each member's share procedure is a module of `shares`, beside every other member's, and each share is a resource kind its module renders, observes, diffs, and changes:
- Observation reads each share the request wants and each share the unit's record holds into observed records
- Diff yields each share's operations, and a share the server holds and no request wants is retired
- `deployment` walks those operations with every other kind's, under the bound of the server's endpoint
- No trait joins the members: each module reaches its own server, and no other crate reaches one

Each member is reached at the loopback port the record holds for each container port its member module states:

| [INDEX] | [MEMBER]   | [CLIENT]                    | [REACHED_AT]                                     |
| :-----: | :--------- | :-------------------------- | :----------------------------------------------- |
|  [01]   | PostgreSQL | `sqlx`                      | Server port, and PgBouncer's port for each login |
|  [02]   | ClickHouse | `clickhouse`                | HTTP port, as its admin user                     |
|  [03]   | Valkey     | `redis`                     | Its port, as user `default`                      |
|  [04]   | SeaweedFS  | `aws-sdk-s3`, `aws-sdk-iam` | S3 port, signed by its admin key                 |

- Each client runs inside the engine, so a database per test starts no process
- IAM calls are one HTTP request each, where `weed shell` starts a process for each call
- Each member looks up every port, admin secret, and share key of the record before its first request to the server
- Every missing port, secret, and key, and every share a member cannot read, is reported together, each naming the instance

## [07]-[EMBEDDED]

Embedded members run inside their app's process and hold no instance:

| [INDEX] | [MEMBER] | [STORAGE]                                         | [PATH_OUTPUT]         | [BACKUP]                                  |
| :-----: | :------- | :------------------------------------------------ | :-------------------- | :---------------------------------------- |
|  [01]   | SQLite   | File on its app's volume                          | File path             | `VACUUM INTO` a new file, then its upload |
|  [02]   | DuckDB   | DuckLake: catalog in PostgreSQL, data in a bucket | Both requests' values | Its database's and bucket's own           |

SQLite:
- `VACUUM INTO` writes a consistent snapshot of a live database into a file that must not exist, and blocks no writer in WAL mode
- Maintenance job runs it daily in a one-off container on its app's volume, then uploads that file into the environment's backup bucket
- Restore puts a chosen file back on the volume while its app's processes are stopped
- Volumes hold one writer, so an app holding SQLite runs one replica, and the plan refuses `replicas` past one by name
- SQLite's file format reads across every release of its library, so its upgrade is the app's own dependency and no engine step

DuckDB:
- One process holds a DuckDB file for writing, and no other process opens it while that writer holds it, so no backup reads it from outside
- DuckLake keeps DuckDB's tables as Parquet files under a bucket prefix and their catalog in a PostgreSQL database, which many processes write at once
- Its catalog is a `postgres()` request of its app and its data a `bucket()` request, so DuckDB adds no request and no instance
- Backup, restore, and moves of its data are those of its database and bucket shares, so no form of its own exists
- Replicas of its app write one lake, and a growth to more machines or a cluster moves no row
- DuckLake's catalog takes PostgreSQL 12 or later through DuckDB's `postgres` extension, and its data path takes the bucket's endpoint and key

## [08]-[FEATURE_FLAGS]

Feature flags are a request `flags()` under `needs`, served by flagd, the category's default member, over OFREP:
- Flag values are `set` rows of the environment
- Apps read each flag through their language's OpenFeature provider, and no flag service's address enters their code
- OpenFeature holds a provider in each language an app is written in
