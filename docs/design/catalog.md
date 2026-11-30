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
|  [15]   | SMS                   | App         | Relay's capture             | None     | Send queue and number           | Relay or vendor   |
|  [16]   | Feature flags         | App         | `flagd`                     | None     | Flags over OFREP                | Server            |
|  [17]   | Authorization         | App         | OpenFGA                     | None     | Store per request               | Server            |
|  [18]   | API gateway           | App         | Engine's gateway            | None     | Keys an app issues              | Server            |
|  [19]   | Inference gateway     | App         | Engine's gateway            | None     | Key of its own per app          | Server            |
|  [20]   | Device ingress        | App         | Eclipse Mosquitto           | None     | Backend client per request      | Server            |
|  [21]   | Over-the-air updates  | App         | Mender server               | None     | Update service of its app       | Server or vendor  |
|  [22]   | Reverse proxy and TLS | Environment | Traefik                     | None     | Route per app                   | Server or vendor  |
|  [23]   | Telemetry             | Environment | Victoria store per signal   | None     | Endpoint per machine            | Server or vendor  |
|  [24]   | Backup                | Environment | Object storage              | None     | Path per instance               | Vendor or machine |
|  [25]   | Secrets               | Backend     | Secret store                | None     | Named values                    | Bucket or vendor  |
|  [26]   | DNS                   | Environment | Zone                        | None     | Records per route               | Vendor            |
|  [27]   | Edge                  | Environment | Records per machine         | None     | Host per route                  | Records or vendor |
|  [28]   | Models                | Environment | Model server vLLM           | SGLang   | Model per stated instance       | Server            |

Requests naming each category:
- Relational database is `postgres({...})`, search index and vector index are `pg_textsearch` and `vector` in its `extensions`
- Analytical database is `clickhouse({...})`, and a time series is a table its `structure` states or a stream its `streams` moves
- Object storage is `bucket(...)`, cache `cache()`, key-value store `kv()`, queue `queue(...)` and `receive(...)`, stream `stream(...)`
- Identity is `identity(...)`, authorization `authorization(...)`, mail `mail(...)`, SMS `sms(...)`, and feature flags `flags()`
- API gateway is `keys(...)`, inference gateway `inference([...])`, model serving `instance(models, ...)`, device ingress `mqtt()`, and over-the-air updates `updates(...)`
- Embedded analytics takes a `postgres()` and a `bucket()` request of its app, whose values app code passes to DuckLake
- Embedded database is `sqlite()`, a file on a volume of its own request that the app's own processes open

Categories a value of another kind serves, with no member of the catalog:

| [INDEX] | [CATEGORY]     | [SERVED_BY]                                                      |
| :-----: | :------------- | :--------------------------------------------------------------- |
|  [01]   | Sandboxes      | Container with an expiring lifetime, `zirbana sandbox`           |
|  [02]   | Audit logs     | Environment's append-only audit log, which no row states         |
|  [03]   | Change capture | `stream({ changes })`, committed changes of a PostgreSQL request |
|  [04]   | Exports        | `bucket({ streams })`, a stream's entries written as files       |

Products that raise a category question sit as follows:
- PostgreSQL is its category's sole member, and documents are its `jsonb` columns under GIN indexes, so no document store stands apart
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
- Vendor-only categories (payment events, push, vendor models, DNS zones) name no member, since each request is its vendor's own builder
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
|  [05]   | Member   | Options            | Fields a consumer can set, every form holding each                                   |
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
- No operator runs in a cluster: the engine holds each member's copies, failover, backup, and upgrade under both values of `scheduling`
- Embedded members have no instance: each states its storage, a path output, and its backup alone
- Each member states which values of `scheduling` it has a form for, and whether it runs on one machine, many, or both

Members enter a category by one rule, which keeps each default replaceable:
- Each category holds one default and any count of other members, each written once against its category's interface
- Members enter with an open license, a release within the past year, their category's common interface, and a stated backup path
- Members whose repository is archived leave their category
- Consumers add a part the catalog lacks as a composed part: a container of their environment holding a `volume`, reached by a `needs` key
- Its outputs are `HOST` and `PORT`, a process reference's, and its credentials are the app's `secret()` settings and the container's `env`
- Its image and upgrades are its writer's, since no member module states its data's format
- Its volume is a project folder of its machine's store filesystem, under a limit of its own as each stateful instance's
- Daily backup freezes the container's cgroup, as `docker pause` and K3s's containerd do, clones each file into a staging folder, and thaws it
- Reflink clones share each file's extents and copy no bytes, so the pause lasts a walk over files and extents, and the upload reads the clone
- `plan` prints that pause's length, measured at the last backup
- Staging folders are a project of their own, since XFS charges shared extents to each clone's project, doubling a clone's use beside its source
- Each process stands frozen at one instant and each clone flushes its file's dirty pages first, so the copy holds every write made before the freeze
- Restore puts a chosen copy into the folder while the container is stopped, and a move copies the folder behind a stop, as a one-holder volume moves
- Every copy is crash-consistent, the state a power loss leaves, which a store that survives a crash recovers from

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
- Vendor forms serve one category under that category's interface in place of its member, and a vendor service fits where it holds that contract whole
- Every form holds every option of its member, so a change of form refuses no option and a request reads alike under each
- Options a form's vendor lacks are a gap of that form, closed in the engine or by a vendor holding them, never by a consumer's rewrite
- Instances holding an option their hosted form's vendor lacks take their member's self-hosted form, which `plan` prints with that option
- Hosted forms a `place` row's `on` names, and environments with no machine, leave no self-hosted form to take
- Planning refuses such a request by name, naming the option and the form
- Hosted forms hold their vendor's service alone, passing no raw vendor API field
- Hosted forms ignore `scheduling`
- Hosted forms take `major` of their instance and serve it where their vendor serves that major, refusing another naming the majors it serves

Categories take a hosted form where a vendor's service holds their contract:

| [INDEX] | [CATEGORY]           | [HOSTED_FORM]               | [CONTRACT]                                                               |
| :-----: | :------------------- | :-------------------------- | :----------------------------------------------------------------------- |
|  [01]   | Relational database  | `neon.postgres()`           | Neon project per instance, databases and roles by SQL, its pooler        |
|  [02]   | Relational database  | `google.postgres()`         | Cloud SQL instance at the majors it serves, to 18, and both extensions   |
|  [03]   | Search index         | Relational form's           | Its vendor holding `pg_textsearch`, Cloud SQL's, else self-hosted        |
|  [04]   | Vector index         | Relational form's           | Its vendor holding `vector`, which Neon holds at 0.8.7 on 19             |
|  [05]   | Analytical database  | `clickhousecloud.service()` | Service per instance, databases and users by SQL                         |
|  [06]   | Time series          | Analytical form's           | Tables of its service                                                    |
|  [07]   | Cache                | `aiven.cache()`             | Aiven for Valkey, evicting by `allkeys-lru`, persisting nothing          |
|  [08]   | Key-value store      | `azure.redis()`             | Azure Managed Redis per request, never evicting, append-only each second |
|  [09]   | Queue, stream        | Relational form's           | Work schema as SQL in its databases                                      |
|  [10]   | Object storage       | `cloudflare.r2()`           | R2 buckets with conditional writes, options through Cloudflare's API     |
|  [11]   | Object storage       | `aws.s3()`                  | S3 buckets with conditional writes, options through Cloud Control        |
|  [12]   | Object storage       | `google.storage()`          | Cloud Storage buckets behind the engine's S3 front                       |
|  [13]   | Object storage       | `azure.blob()`              | Blob containers behind the engine's S3 front                             |
|  [14]   | SMS                  | `telnyx.sms()`              | Messaging profile per environment, each text sent by Telnyx's API        |
|  [15]   | Over-the-air updates | `mender.hosted()`           | Hosted Mender tenant at the region the environment's `residency` allows  |
|  [16]   | Backup               | Any object storage form     | Bucket per environment, B2's holding a `backup` bucket alone             |
|  [17]   | Embedded members     | None                        | Library inside its app, its data on its app's volume or in its lake      |
|  [18]   | Edge                 | `cloudflare.tunnel()`       | Tunnel per environment, a connector beside each proxy, a CNAME per host  |

- Refusals hold only where no vendor's service holds a category's contract, and each names that fact
- ClickHouse Cloud's module is `zirbana/clickhousecloud`, since Python resolves `zirbana.clickhouse` to the request alone

Hosted objects that hold no mark take their ownership claim by one rule:
- Neon projects and R2 buckets hold no tag, label, or description, so neither carries an ownership mark
- Each takes a name derived from the vendor account, the backend, the environment, and the instance or share, cut to its vendor's limit
- That name is the claim: the unit's last-applied record holds it with the physical identity its `Create` returned
- R2 enforces it, a bucket's name being unique in its account and jurisdiction, and Neon does not, a project's name being free text
- Plans read every object of the derived name, and one the record holds is the instance
- R2 buckets of the derived name that a `Request` with no `Outcome` names are taken by `Import`, since R2 holds that name for one bucket
- Neon's name is a search alone, so each `Create` names its project the derived name and 8 hex digits of its `Request`'s idempotency key, which no other create holds
- Pending `Request`s take by `Import` the one project whose name holds their own digits, and its record keeps that project's id
- Any other match, or more than one, leaves the operation `Unresolved`, naming each project, and taking one in is an `Import` a person states

Stores' credentials a vendor returns at create alone, with no idempotency key, are Cloudflare account tokens, AWS IAM and SeaweedFS access keys, Cloud Storage HMAC keys, B2 application keys, and ClickHouse Cloud passwords:
- Each is sealed by the `Create` that returns it, and a lost one leaves its operation `Unresolved`
- Next plans find each by the identity its issuer lists: a token's or B2 key's derived name, else the keys its share's own principal holds
- Principals are an IAM or SeaweedFS user for access keys and a service account for HMAC keys, each a share's alone
- Keys the record lacks among them are the lost one, each a `Delete`, then a new `Create`, both of cause `Pending` and applied by a person
- ClickHouse Cloud passwords are set again in place by `instancePasswordUpdate`, since their service holds them and no delete applies

## [04]-[SHARES]

- Unnamed requests are private to their app, and their owner text is `<app>.<key>` (`portfolio.db`)
- Named requests belong to the backend with their name as owner text, and a second app shares one by passing that same value
- Identity of a shared thing survives in a document that way, and a request takes a name only to be shared, as `queue('uploads')` and `bucket('images')` do
- Shares are identified by their owner text, which is unique since a name holds no `.`, and how a member spells it enters with its form
- Shares are resources of the graph: each sits inside a running server, drifts, and holds no label, so its procedure observes, creates, and retires it
- Shares are made after their server passes its readiness gate
- Removing a stateful row never deletes data, so retiring a share refuses its new logins, ends its open sessions, and keeps its data
- Deleting a database, bucket, prefix, or queue is a separate stated act, since a drop at retire loses data a removed line held
- Fixture's shares are dropped at the end of its block

Each member retires a share by its own mechanism:

| [INDEX] | [MEMBER]   | [NEW_LOGINS]                                        | [OPEN_SESSIONS]                          |
| :-----: | :--------- | :-------------------------------------------------- | :--------------------------------------- |
|  [01]   | PostgreSQL | `ALTER ROLE … NOLOGIN`                              | `pg_terminate_backend` of each, by role  |
|  [02]   | ClickHouse | `ALTER USER … HOST NONE`                            | `KILL QUERY WHERE user = '<user>' SYNC`  |
|  [03]   | Valkey     | User line `off` in its ACL file, then `ACL LOAD`    | `CLIENT KILL USER <user>`                |
|  [04]   | SeaweedFS  | `UpdateAccessKey` of the record's key to `Inactive` | None, since each request is signed alone |
|  [05]   | RustFS     | `set-user-status` of the share's user to `disabled` | None, since each request is signed alone |
|  [06]   | Queue      | Grants revoked                                      | Its roles' sessions, as PostgreSQL's     |

## [05]-[SPELLING]

Inside its member a share's spelling is its owner text in lower case with each `.` written as its category's character, `_` in every category and `-` in a bucket: `portfolio.uploadQueue` is `portfolio_uploadqueue`, and bucket `portfolio-files`. A bucket name holds no `_` and no upper case, and no name or key holds a `_`, so each spelling keeps the length of its owner text, and a limit measured on owner text holds for the spelling.

- Each category's rule, its `.` character, limit, and refused endings, is data of that category in `document`, refusing what any member refuses
- Changes of member therefore refuse no share: RustFS 1.0.7 accepts `a-s3alias`, which SeaweedFS 4.55 refuses
- One function of `plan`'s resolution reads the rule, with no branch per category, and each share carries its spelling
- Spellings their category refuses, a bucket ending `-s3alias`, are `Unhonored` at `Field::Name` of their owner by `By::Spelling`
- Names hold no `--`, so a bucket's `xn--` never arises
- Owner text past its category's limit is `Unhonored` at `Field::Name` by `By::Limit`, naming the limit
- Bucket owner text under 3 characters, a named bucket's alone, is `Unhonored` the same way, since every store refuses a shorter bucket name
- Shares of one category whose spellings meet are refused at check, naming both: private `a-b.c` and named `a-b-c` both spell bucket `a-b-c`
- Keys of one app equal but for case are refused at check, naming the app and those keys, since lower case joins their shares

Each limit is its member's own, measured on owner text:

| [INDEX] | [SHARE]                               | [LIMIT] | [REASON]                                                                          |
| :-----: | :------------------------------------ | :-----: | :-------------------------------------------------------------------------------- |
|  [01]   | Bucket                                |   63    | Bucket names are 3 to 63 characters                                               |
|  [02]   | Database                              |   51    | Rotation's `<spelling>_owner_clone` fits 63 bytes, where PostgreSQL cuts silently |
|  [03]   | Queue or stream database              |   51    | Own database of a queue or stream keeps a database's limit                        |
|  [04]   | Sender role                           |   57    | Rotation's `<spelling>_clone` of a sender's role fits 63 bytes                    |
|  [05]   | Queue name, cache or key-value prefix |  None   | Queue names are a value of the work schema, which nothing cuts                    |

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
|  [05]   | RustFS     | `aws-sdk-s3`, `aws-sigv4`   | S3 port and its admin API, by its admin key      |

- Each client runs inside the engine, so a database per test starts no process
- IAM calls are one HTTP request each, where `weed shell` starts a process for each call
- Each member looks up every port, admin secret, and share key of the record before its first request to the server
- Every missing port, secret, and key, and every share a member cannot read, is reported together, each naming the instance

## [07]-[EMBEDDED]

Embedded members run inside their app's process and hold no instance:

| [INDEX] | [MEMBER] | [STORAGE]                                         | [PROPERTIES]          | [BACKUP]                                     |
| :-----: | :------- | :------------------------------------------------ | :-------------------- | :------------------------------------------- |
|  [01]   | SQLite   | File on a volume of its request                   | `PATH`                | `VACUUM INTO` a new file, then its upload    |
|  [02]   | DuckDB   | DuckLake: catalog in PostgreSQL, data in a bucket | Both requests' values | Catalog's to a time, then each file it names |

SQLite is the request `sqlite()` under `needs`, which takes no option:
- Each request holds a volume of its own, `<app>.<key>`, mounted into every process of its app at `/var/lib/zirbana/<key>`
- `PATH` is the database file on it, `/var/lib/zirbana/<key>/<key>.db`, and its record holds `path`, which app code opens with its own SQLite library
- Under `local` the volume is a folder of the engine's folder for its backend, app, and key, and `exec` receives that folder's file as `PATH`
- Fixtures give each test a new file in a folder of their own, removed at the end of its block
- Every process of an app holding `sqlite()` runs on the machine holding its volume, any count of replicas there, since SQLite's locks hold within one host
- Placement takes the volume and every process of its app as one group on one machine, recorded as a stateful instance's
- `place` rows moving the whole group to another machine are a move of the volume the plan shows
- `place` rows leaving no one machine for every process of the group are refused at planning, naming each row
- Rows stating neither `on` nor `replicas` run a copy on every machine, so such a row is among them
- Under `'cluster'` the volume is a `ReadWriteOnce` claim, and every pod of the app takes node affinity to the node holding it
- Engine creates the file at the request's first apply under `PRAGMA journal_mode=WAL`, which the file keeps for every later connection
- `VACUUM INTO` writes a consistent snapshot of a live database into a file that must not exist, blocking no writer in WAL mode
- Under a rollback journal its read holds every writer for its length
- Maintenance job runs it daily in a one-off container as the user its app's processes run as, so a `-shm` file it makes stays theirs
- Its file goes to a staging folder of the store filesystem outside the volume's project limit, then uploads into the environment's backup bucket
- Restore stops the app's processes, moves `<key>.db` and its `-wal`, `-shm`, and `-journal` files into `before-<time>/` on the volume, and puts the chosen file in place
- SQLite replays a `-wal` file left beside a database over it, so no restored file meets the old one's
- Restored files pass `PRAGMA integrity_check` in a one-off container before the app's processes start again
- Moves to another machine copy the volume behind a stop of the app's processes, as a one-holder volume moves
- SQLite's file format reads across every release of its library, so its upgrade is the app's own dependency and no engine step

DuckDB:
- One process holds a DuckDB file for writing, and no other process opens it while that writer holds it, so no backup reads it from outside
- DuckLake keeps DuckDB's tables as Parquet files under a bucket prefix and their catalog in a PostgreSQL database, which many processes write at once
- Its catalog is a `postgres()` request of its app and its data a `bucket()` request, so DuckDB adds no request and no instance
- Replicas of its app write one lake, and a growth to more machines or a cluster moves no row
- DuckLake's catalog takes PostgreSQL 12 or later through DuckDB's `postgres` extension, and its data path takes the bucket's endpoint and key
- DuckLake writes each data file once and deletes it only in a cleanup after its snapshot expires, so a snapshot names files the bucket held then
- Observation finds each lake by the `data_path` of its catalog's `ducklake_metadata` table, read in each database of the app's `postgres()` requests
- That path names a bucket of the app, which joins its catalog database as one lake
- Restore takes the catalog database to its time, then writes into an empty bucket each file that catalog names, from its oldest daily copy
- Expiry schedules a file's deletion, and cleanup deletes it after `delete_older_than`, 2 days unless the app sets less, so the daily pass after a file's write copies it
- Files no copy holds, under a `delete_older_than` below a day, refuse the restore by name
- Restored lakes serve once every file their catalog names reads back, checked before the app starts
- Moves carry both shares behind one fence, and the target serves once every file of the catalog's newest snapshot reads back

## [08]-[FEATURE_FLAGS]

Feature flags are a request `flags({ <name>: <default> })` under `needs`, served by flagd, the category's default member, over OFREP:
- Each flag's type is its default's, one of OpenFeature's: boolean, string, number, or object
- `set(app, { <key>: { <name>: <value> } })` overrides a flag of that request in one environment, and a value of another type or an absent flag is refused at check
- Its properties are `URL`, flagd's OFREP endpoint, and `SELECTOR`, `flagSetId=<app>.<key>`, which its provider sends as the `Flagd-Selector` header
- One flagd serves its environment, reading one flag file the engine writes, each request's flags under a flag set of its own spelling
- Changed flags rewrite that file at the apply, and flagd reloads it with no restart
- Fixtures run a flagd of their own per scope, serving each flag at its default
- Apps read each flag through their language's OpenFeature provider, and no flag service's address enters their code
- OpenFeature holds a provider in each language an app is written in

## [09]-[CHANGE_CAPTURE]

Change capture is `stream({ changes: <postgres request> })`, a stream of its app whose entries are the committed row changes of that request's database:
- Entries are `{ table, op, key, before, after, unchanged, lsn, at }`, `table` schema-qualified and `op` one of `read`, `insert`, `update`, `delete`, and `truncate`
- `before` holds the replica identity's columns, the key under a default identity on a delete and on an update changing it, and the whole old row under `FULL`
- `after` holds the new row but each out-of-line value an update left unchanged, which pgoutput marks `u` and sends no value of, and `unchanged` lists those columns
- `lsn` is the change's own WAL position, which pgoutput's `XLogData` message carries for each change, and a `truncate` entry holds its table alone
- Mover reads the database through a logical slot of decoder `pgoutput` and a publication `FOR ALL TABLES EXCEPT` the work schema's tables
- Slot and publication are each spelled `<spelling>_cdc`, which fits 63 bytes
- Publications over every table hold each schema an app or folder makes, and PostgreSQL takes no exception in `FOR TABLES IN SCHEMA`
- PostgreSQL refuses an update or delete of a table lacking a replica identity in any publication that publishes them, whatever another publishes
- Each captured database so takes an event trigger of the engine's at `ddl_command_end`
- It sets `REPLICA IDENTITY FULL` on each table made with no primary key, in the transaction that made it
- `plan` names each table under `FULL`, whose updates write the whole old row to WAL
- First read takes the slot's exported snapshot, writing each row as `read`, then decodes from the slot's position
- Snapshot and changes meet at the slot's LSN, so no change is lost or read twice between them
- Snapshots live only while their exporting connection does, so a read broken before its end starts again from a new slot and snapshot
- Rows a broken read already wrote stay as `read` entries and are written again, since a `read` states a row's value and holds no change
- Mover writes a transaction's entries and its LSN into the stream in one transaction, and confirms that LSN to the slot only after that commit
- Replay after a crash meets the stream's kept LSN and writes nothing twice
- `max_slot_wal_keep_size`, applied at each checkpoint, is the volume's free space less twice `max_wal_size`, read at each apply, and each slot's `safe_wal_size` and lag are metrics with an alert
- Slots invalidated past that bound restart from a new snapshot, its entries again as `read`, and the stream's `dropped` names the gap
- Restores leaving the slot's `confirmed_flush_lsn` past the stream's kept LSN restart the same way, as does a source whose slot is gone
- PostgreSQL decodes no change below a slot's `confirmed_flush_lsn`, so a capture never reaches back past it
- Slots take `failover = true`, and every standby runs `sync_replication_slots = on` with `hot_standby_feedback = on`, its `primary_slot_name`, and `dbname=postgres` in its `primary_conninfo`
- Slot sync opens a normal connection, so `streaming_replica` logs into database `postgres`, which `PUBLIC` holds `CONNECT` on
- Primaries list each standby's physical slot in `synchronized_standby_slots`, so a logical slot confirms no change a standby lacks and a capture resumes at the promoted standby
- Under `neon.postgres()` the engine turns on the project's logical replication, which Neon holds once on, restarting every compute once inside the window
- Neon holds 10 slots a project and removes a slot with no progress for about 40 hours, which restarts its capture as above
- Movers connected to a Neon slot keep its compute from suspending
- Under `google.postgres()` the engine sets flag `cloudsql.logical_decoding`, which restarts the instance inside the window
- `plan` prints each of those facts beside each capture
- Removal drops the slot, publication, and event trigger, and keeps every entry for the stream's `retention` and every source row
- Workers read the stream as any stream, and `clickhouse({ streams })` or `bucket({ streams })` moves it on

`pgcopydb` follows a snapshot copy by logical decoding to one LSN, and Debezium names a snapshot row `read`: both shapes are taken here.
