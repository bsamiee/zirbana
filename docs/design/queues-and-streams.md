# [QUEUES_AND_STREAMS]

Queue and stream are catalog categories, and PostgreSQL serves both through the work schema, SQL of the worker's own.

## [01]-[TERMS]

Terms this subject defines for every other:

| [INDEX] | [TERM]         | [MEANING]                                                                 | [FIELD_WORD]                  |
| :-----: | :------------- | :------------------------------------------------------------------------ | :---------------------------- |
|  [01]   | Work schema    | Schema `zirbana` of the worker's migrations in each database holding work | River's job tables            |
|  [02]   | Home           | Database a queue's jobs sit in and its workers lease from                 | Queue's database              |
|  [03]   | Lease          | One delivery's hold on a job or a stream entry until its deadline         | SQS visibility timeout        |
|  [04]   | Delivery token | Identity of one lease, fencing every call that names it                   | Kafka share group acquisition |
|  [05]   | Relay role     | Role of the relay in an app's database, leasing its integration queues    | Database role                 |

## [02]-[STORES]

Each category has one store:
- Queues sit in PostgreSQL, in each queue's home, with no server of their own
- Streams are logs, each in a database of its own on the environment's PostgreSQL instance
- No cache serves a queue or a stream, since a cache evicts, and Valkey serves no stream
- No queue uses pgmq: its `delete`, `archive`, and `set_vt` match a message id alone with no delivery fence, and its upgrades alter every queue table
- Queue names in pgmq stop at 47 characters, its archive conversion leaves a `-` unquoted, and its table holds no delivery token, key, or journal entry
- No log uses pg_partman: its `create_partition` takes one control column, and a log partitions by `(stream, position)`
- PostgreSQL's image holds no pgmq, and pg_partman stays in it as an extension a request creates, outside the preload
- Tables per queue build an identifier from a queue's name, where River, Oban, Graphile Worker, and pg-boss hold one table per database

NATS JetStream is no member of the stream category:
- At full durability the log took more sends a second than JetStream, PostgreSQL's group commit flushing many senders where `sync_interval: always` flushes each write
- At each store's lossy setting JetStream lost up to 2 minutes of acknowledged entries on a host crash, and PostgreSQL 600 ms
- Transactional sends need receipts whatever serves a stream, and NATS holds each id it deduplicates in memory for no longer than `max_age`
- Logs restore with their instance, every PostgreSQL vendor hosts them, and they add no server, image, account, or backup path
- Past one primary's write rate the form holds no stream, and JetStream or Kafka would enter there as a second member under the same consumer words

## [03]-[HOMES]

Each queue has one home, which holds its jobs and where its workers lease:
- Private queues are homed in their app
- Named queues are homed in the one app whose `needs` holds each as `receive(<queue>)`, every other app naming it a sender
- Receiving apps home a queue in their one PostgreSQL request
- Apps holding more than one PostgreSQL request name one by `database` on `receive(<queue>, { database })` or `queue({ database })`
- Apps holding no PostgreSQL request home each queue in a database of that queue's own, spelled from its owner `<app>.<key>`
- Spelling from the owner keeps every home in place when an app adds a key
- Such databases, and a stream's, keep a database's limit of 51 bytes of owner text
- Senders holding no PostgreSQL request send into the home under a role granted `send` and `emit` alone
- Workers and senders reach a home at the pooled endpoint, since the work schema takes transaction locks alone
- Queue names are column values of the work schema, which nothing cuts

Homes follow `receive`, since a completion joins only a transaction on its home's database and nothing of a worker's sources reaches a plan. Queues of one app can commit in separate databases. The field is `database`, since `in` is a keyword of Python, C#, and Rust.

Refusals of a home, each naming the queue or the app:

| [INDEX] | [REFUSED]                                                                     | [WHEN]          |
| :-----: | :---------------------------------------------------------------------------- | :-------------- |
|  [01]   | Named queue that no app receives                                              | Check           |
|  [02]   | Named queue that more than one app receives                                   | Check           |
|  [03]   | App receiving a queue among more than one PostgreSQL request with no database | Check           |
|  [04]   | `database` naming no PostgreSQL request of its app                            | Check           |
|  [05]   | `serves` naming a queue, whose home its receiver derives                      | Check           |
|  [06]   | Worker over a queue not homed at its `URL`, naming the receiving app          | Its first lease |

## [04]-[WORK_SCHEMA]

### [04.1]-[INSTALLER]

Work schema is the worker crate's ordered SQLx migrations, and the worker's one installer runs them:
- Installer is `install` of the worker crate, which the engine calls through its crate edge and a program with no backend calls through the library
- It takes a direct connection, never transaction-mode PgBouncer, since SQLx's migrator holds a session advisory lock keyed by the database's name
- Migrator creates schema `zirbana` and its ledger `zirbana.migrations`, and applies each migration the ledger lacks in a transaction of its own
- Migrator refuses a ledger holding a migration it lacks, a changed checksum, or a dirty migration, naming the version
- Installer writes each home's row, each row of a queue homed elsewhere naming its receiver, each home's sender roles, and each runtime role's grants
- `EXECUTE` of `PUBLIC` on the schema's functions is revoked by a migration, so no installer holds a step of its own
- Schema version is the highest applied migration in the ledger, and no table restates it
- `zirbana.cores()` answers the oldest core the installed schema serves, which a migration raises only when it removes what an older core calls
- Cores accept a schema at or past their minimum whose `zirbana.cores()` is at or below their own, read on each new connection of a pool
- Additive migrations keep `zirbana.cores()`, so workers of the replaced release run through the next release's migration
- Removals wait for a release after every older core retired, as `pgroll` contracts after the old release stops
- Databases outside that range refuse the worker by `Version`, naming the version held

Engines install it in every PostgreSQL database of every app that names a queue or a stream, and in each stream's database. In a program with no backend, the library's `install` takes each home's name, whether it is a stream, its retention, and the roles that send to it.

Installing a database:
1. Engines make the database's runtime, mover, and sender roles, and grant the mover `CONNECT, CREATE`, the steps a superuser alone takes
2. Movers run the installer, so the mover owns every object
3. Runtime roles of the database's name take `USAGE` and every right on the schema's tables, sequences, and functions
4. Each database takes one `zirbana.queue` row per queue and stream its app names, through `zirbana.home` where it is the home
5. Rows of a queue homed elsewhere name the home's app as `receiver`, and a stream's database holds the stream's home row

### [04.2]-[RELATIONS]

| [INDEX] | [RELATION]             | [HOLDS]                                                                                                 |
| :-----: | :--------------------- | :------------------------------------------------------------------------------------------------------ |
|  [01]   | `zirbana.self`         | One row: origin id, restore window, last lift and its writers, oldest horizon and when first read       |
|  [02]   | `zirbana.queue`        | Per queue: stream or not, receiver, retention, window, floor, senders, paused, mark, last fired instant |
|  [03]   | `zirbana.job`          | Jobs homed in the database: state, partition, priority, delivery, deadline, and run's version           |
|  [04]   | `zirbana.outbox`       | Sends and emissions bound for another home, ordered by a sequence, with digests                         |
|  [05]   | `zirbana.received`     | Receipt per accepted id: origin, queue, source sequence, digest, job, disposition, acceptance number    |
|  [06]   | `zirbana.high`         | Highest acceptance number the home accepted                                                             |
|  [07]   | `zirbana.op`           | Journal entries of a run by ordinal and kind, pending or completed, with deadlines and outcomes         |
|  [08]   | `zirbana.event`        | First emission per queue and name                                                                       |
|  [09]   | `zirbana.intake`       | Stream sends waiting for a position                                                                     |
|  [10]   | `zirbana.head`         | Per stream: next position, range width, allocation, dropped count                                       |
|  [11]   | `zirbana.log`          | Stream entries, partitioned by `(stream, position)`                                                     |
|  [12]   | `zirbana.partition`    | Per log partition: its stream, its lowest position, and its table                                       |
|  [13]   | `zirbana.reader`       | Per stream and group: kept position, reach, token, deadline, attempt, visibility, dropped count         |
|  [14]   | `zirbana.limit`        | Per queue and partition: pause, the rate's next arrival time, last served instant                       |
|  [15]   | `zirbana.code_version` | Per queue and code version: the instant its first lease took work                                       |

- Keys take a unique index over waiting jobs of one queue and partition, so a key is free once no waiting job of its partition holds it
- Jobs, outbox rows, intake entries, code versions, heads, and readers name their queue by the text its writing function checked
- No foreign key names `zirbana.queue`, since one would hold every concurrent writer on that row's lock
- Dead work holds its cause in header `dead`, and no column restates it
- Structured shares take a database holding only the schema's relations as fresh

Lease invariants are row checks, so every fence compares present values and no null decides one:
- Job delivery and deadline are both present or both absent
- Only a waiting job holds a delivery, and a finished time marks every job that is no longer waiting
- Reader token and deadline are both present or both absent
- Writes breaking one fail with `23514`, so no function reaches a fence over a half-held lease

### [04.3]-[ERRORS]

Errors the schema raises, each inside its caller's transaction, aborting that transaction with every effect beside the call:

| [INDEX] | [CODE]  | [RAISED_BY]                                                                                              |
| :-----: | :------ | :------------------------------------------------------------------------------------------------------- |
|  [01]   | `ZW001` | Lease call whose delivery no longer holds its job, or stream call whose token or delivery lapsed         |
|  [02]   | `ZW002` | Queue or stream name the database does not know, naming it                                               |
|  [03]   | `ZW003` | Stream's send stating `key`, `delay`, `partition`, or `priority`, or an emission to a stream             |
|  [04]   | `ZW004` | Replay meeting another entry than its next recorded one                                                  |
|  [05]   | `ZW005` | Call or spawn outside a name's home, naming its home, or a lease on a stream and a group read on a queue |
|  [06]   | `22004` | Wait stating no timeout                                                                                  |
|  [07]   | `23514` | Headers that are no object of text values, or a write breaking a lease invariant                         |
|  [08]   | `42P01` | `zirbana.dropped` naming a position at which no log partition of its stream begins                       |
|  [09]   | `42501` | Send or emission by a role with no table right of the schema and absent from the name's home row         |
|  [10]   | `55P03` | Batched call waiting past its bounded lock wait                                                          |

SQLSTATE decodes once into a typed code: `ZW001` to `ZW005` as their variants, and classes `08`, `40`, `53`, `55`, `57`, and `58` as transient ones, which the core retries after a rest.

## [05]-[ROLES]

Each grant is made per database, never by default privileges, which would grant every later queue of every app:
- Movers hold a login role `<database>_mover` in each database holding the work schema, and own the schema there
- Movers own the schema, since attaching a partition needs ownership
- Senders holding no PostgreSQL request hold a login role spelled from their own owner text, 63 bytes at most
- Such a sender's role takes `CONNECT` on the home, `USAGE` of schema `zirbana`, and `EXECUTE` of `zirbana.send`, `zirbana.emit`, `zirbana.version`, and `zirbana.cores` alone
- Such a role sends and emits only to the queues whose home row lists it, and every other queue of that home refuses it
- Receivers and senders holding a database take no role of their own, and their runtime role serves
- Relay roles lease and complete that app's integration queues alone
- `zirbana.send` and `zirbana.emit` run as their owner with `search_path` fixed to `pg_catalog, pg_temp`, so a role with no table right sends

## [06]-[SENDING]

`zirbana.send(name, message, key, delay, headers, partition, priority)` is public by this product's documentation, so a process sends without the worker library and inside its own transaction, as River, pg-boss, and Graphile Worker let a caller enqueue. App code sends through its own database's connection.

Each send returns its id:
- Outside a handler's transaction, ids are `uuidv7()`
- After `zirbana.complete`, `zirbana.step`, `zirbana.sleep`, or `zirbana.wait` in a handler's transaction, the n-th send after it is `md5(<job>/<ordinal>/<n>)` as a uuid
- `<ordinal>` is that call's journal ordinal, and 0 after `complete`
- Reruns after a rollback or a restore send the same ids, so a resend meets its receipt, and separate sends in one step hold separate ids

Where a send goes:
- Apps send from a transaction on any of their PostgreSQL databases, and the mover takes from each
- Each such database holds the work schema and a row per queue and stream its app names
- In a queue's home, a send inserts a job visible after its `delay`, and a key a waiting job of its partition holds merges the send into that job
- Merges keep the waiting job's message, delay, and headers, as River's unique inserts do
- Merged sends return their own id, which a receipt records beside the job holding their key, as a transferred merge does
- In a stream's database, a send enters the stream's intake
- Elsewhere a send commits an outbox row with a digest of its message, which the mover accepts into the home
- Stream sends refuse `key`, `delay`, `partition`, and `priority` by name
- Cores gather one process's concurrent sends into statements within `work_mem`, each send counted at its whole cost, at least one each
- Cost of a send is its name, payload, key, and headers, and a gathered statement one store refuses sends each alone

`zirbana.emit(queue, name, payload)` records an event for waiting runs. In the queue's home it keeps the first emission per queue and name and wakes each run waiting on it, and elsewhere it commits an outbox row the mover accepts as an event.

Schedules enqueue an occurrence by one statement, `zirbana.schedule(name, due)`, over the row of its queue, which belongs to its schedule alone. It raises the row's last fired instant to `due` only where `due` lies past it, and sends that instant in RFC 3339 UTC as a JSON string only where the raise took. The instant never falls, so neither a changed expression nor a replica of another release enqueues an occurrence at or before one already fired.

## [07]-[LEASES]

### [07.1]-[TAKING]

`zirbana.lease(name, attempts, wanted, lease, version, partition)` takes up to `wanted` visible waiting jobs of its queue `FOR UPDATE SKIP LOCKED`, counts one attempt of each, and sets each one's delivery token to a new `uuidv7()`, its deadline and visibility to the lease's end, and its lease's code version. Jobs whose attempt passes `attempts` go dead in that call with header `dead` holding `attempts`, and further jobs are taken in their place, so one call fills every free slot of a worker.

What a lease takes:
- Nothing of a queue whose row holds a pause, nor of a partition whose `zirbana.limit` row holds one
- Jobs bound to `version`, jobs bound to none, and, where `version` is the queue's latest in `zirbana.code_version`, jobs bound to an earlier one, which it rebinds
- Each candidate partition's `zirbana.limit` row, made where missing and locked `FOR UPDATE SKIP LOCKED`, so a partition another lease holds is skipped
- Under that lock, at most the worker's partition `concurrency` less the partition's live deliveries, and only while its rate's arrival time allows
- Highest priority first, then one job from each partition by its last served instant, then a second from each, each partition's by visible time
- Each partition's last served instant and arrival time are raised in the same call, so turns and rates commit with the leases they count

Floors:
- `zirbana.lease` reads its queue at or past the queue row's `floor`, the earliest instant a waiting job of that queue can still be visible
- Leases and completions leave index entries a held snapshot keeps, and a read from the floor walks none older than one lift
- Every write of `visible_at` sets it at or after both the clock it reads and the instant the last lift recorded, reading both while holding `ROW EXCLUSIVE` on `zirbana.job`
- Clocks stepped back so hide no job behind a floor, since no floor passes the last lift's recorded instant
- Accepted jobs and jobs a home move copies are visible no earlier than their write
- `zirbana.lift()` raises each home queue's floor to the earlier of its last recorded instant and the queue's earliest waiting `visible_at`
- `lift` raises floors only once no transaction it recorded holding `ROW EXCLUSIVE` on `zirbana.job` remains in `pg_locks`, then records the instant and those holders anew
- Floors never fall, and a value a lift computes stays safe, so movers lifting at once lose time and never a job
- Writers of other tables and of other databases never hold back a lift

### [07.2]-[BATCHES]

Cores renew and finish leases in batches, one set-based statement each:
- `zirbana.renew(ids, deliveries, lease)` moves the deadline of each lease its delivery still holds, and `zirbana.settle(ids, deliveries, nexts, delays)` marks each job `done`, visible again after its delay, or `dead` with its cause
- Each statement reads its input through `unnest ... WITH ORDINALITY` and returns one outcome per input in input order, so the core pairs each outcome with its lease by position
- Outcomes are `applied`, `busy` where another transaction holds the job's row, and `cancelled` where a cancel ended the job
- `lost` answers where the delivery no longer holds the job or its deadline passed
- Rows are taken `FOR UPDATE SKIP LOCKED`, so a handler's open `zirbana.step` transaction makes its own lease `busy` and stalls no other
- One lapsed lease answers `lost` and rolls back no sibling, as River's completer finishes its batches
- Each statement sets `lock_timeout` to 1 second and `statement_timeout` to 5 seconds, so a migration's lock ends the call with `55P03` and no call outlasts a renewal
- `zirbana.settle` of `done` for a run whose replay consumed fewer entries than its journal holds end it `dead` as `diverged`

Over 50 leased jobs, one row held by an open `zirbana.step` transaction answered `busy` at its own input position with no wait and every other `applied`, one lapsed deadline more answered `lost` beside them, and a table lock held elsewhere ended the renew at 1 second with `55P03`.

### [07.3]-[CALLS]

Calls of a handler name a lease by its job's id and its delivery token:
- `complete`, `step`, `sleep`, and `wait` lock the job's row and raise `ZW001` unless that delivery holds the job and its deadline is past `clock_timestamp()`
- `clock_timestamp()` decides, since `now()` holds the transaction's start
- `complete` marks the job `done` inside the handler's own transaction, and a `zirbana.settle` of that delivery after it answers `lost` and changes nothing
- Sleeps and waits that suspend a run clear its delivery and deadline, give back the attempt, and make the job visible at its deadline
- `complete`, `step`, `sleep`, or `wait` called first in a handler's transaction names its job for the sends after it

Delivery tokens fence every store: a lease that lapsed and that no other reader replaced still raises `ZW001`, where a fence by read count let it complete.

## [08]-[RECORDS]

What an app's accessor returns for a queue or a stream, `store` being `postgres` for both:

| [INDEX] | [REQUEST] | [PROPERTIES]                         | [URL_NAMES]                                         |
| :-----: | :-------- | :----------------------------------- | :-------------------------------------------------- |
|  [01]   | Queue     | `STORE`, `URL`, `NAME`, `TLS`        | Home, or a sender's first PostgreSQL request by key |
|  [02]   | Stream    | `STORE`, `URL`, `NAME`, `APP`, `TLS` | Stream's database                                   |

- Queue records name the home in `URL` for the receiver and for a sender holding no PostgreSQL request
- Senders holding PostgreSQL requests name their first by key in every queue record, since a library send joins no transaction
- Any database of such a sender is a source, so its pick decides only where a library send enters
- One sending database per app gives its process one pool and one gathered statement for every queue it sends to
- `APP` of a stream is the reading app's name, which its worker's group takes
- `retention` is a field of a queue request (`queue('uploads', { retention: '7d' })`, or `queue({ retention })`), 7 days where unstated
- Queue retention sits in the queue's `zirbana.queue` row, which `install` writes in a program with no backend
- Workers' `queue(r.uploads)` takes no retention, since retention is a property of the stored queue and programs share one named queue
- `retention` is a field of a stream request (`stream({ retention: '3d' })`), 7 days where unstated, held in the stream's `zirbana.queue` row

## [09]-[MOVER]

### [09.1]-[TRANSFER]

One mover runs per environment: the worker core's own program, as a derived process, with 2 replicas in a cluster. It carries sends between databases and runs retention and upkeep. In a program with no backend, the cores of each database elect one holder by a session advisory lock over a direct connection, as `install` takes one and River's leader runs its upkeep, and that holder runs the same passes from the same module of the worker crate.

Each transfer takes a source's unacknowledged outbox rows bound for one home by a read holding no lock, then accepts them in one transaction of the home:
- Acceptance locks the home's high-water row and looks each id's receipt up first
- It makes a job, a merge, an intake entry, or an event only for an id holding no receipt
- It then inserts that id's receipt once with its disposition and the home's acceptance number, and raises the home's high-water in that transaction
- Sources then mark each row acknowledged with its acceptance number
- Ids met again with the same digest answer `duplicate`, and with another digest `conflict`
- Takes carry the horizon past which their rows can have lost their receipts, and a home accepts nothing from a take older than it
- Transfers into a home wait while its restore runs, and resume once each source reopened its rows past the restored high-water

Digests fingerprint the whole send record: SHA-256 over the queue, the id, the event, the key, the delay, the partition, the priority, the message as `jsonb`, and the headers, so each writing of one value meets one digest. Conflicts are never retired as delivered: the source parks the row, unacknowledged, a take never carries it again, no retention deletes it, and a parked row holds an alert.

Dispositions of an accepted row:

| [INDEX] | [DISPOSITION] | [MEANS]                                     |
| :-----: | :------------ | :------------------------------------------ |
|  [01]   | `job`         | New job, or entry of a stream's intake      |
|  [02]   | `merged`      | Merged into the waiting job holding its key |
|  [03]   | `event`       | Emission recorded for waiting runs          |
|  [04]   | `duplicate`   | Id accepted earlier with the same digest    |
|  [05]   | `conflict`    | Id accepted earlier with another digest     |

### [09.2]-[PASSES]

- Each take carries the rows whose JSON, as it returns them, fits its session's `work_mem`, and at least one
- Intake moves, retention deletes, and the analytical read carry the rows whose decoded size, `octet_length` of each message's text, fits it
- Stored size would count a compressed message at its compressed bytes, where a pass building rows into one value decompresses each
- `work_mem` bounds sorts and hashes alone, and a pass builds its rows into one value, so the pass applies that bound itself
- Acceptance raises the home's high-water once per pass
- Each pass over a database calls `zirbana.lift()` once

### [09.3]-[RECEIPTS_AND_RESTORES]

- Windows are the oldest point `zirbana restore` accepts for a database's form, and `zirbana restore` refuses a point past one
- Sources delete acknowledged rows past the larger of both windows and one day, and raise each queue's retention mark past every sequence deleted
- Homes drop a receipt once its source's retention mark passes the receipt's source sequence
- Rows a source lacks prove nothing, since a restored source lacks every row written after its restore point, and its mark restores with it
- After a home is restored, each source reopens the rows whose acceptance number passes the restored high-water, then the mover resumes
- Receipts kept until their source's mark accept each id once, where retiring receipts by age accepted one twice
- Reopening compares acceptance numbers and no clock, so a row past the high-water was accepted after the restore point

### [09.4]-[RETENTION]

Retention runs once a minute in passes of the same bound:
- Finished and dead jobs past their queue's `retention` are deleted
- Receipts their source's mark passed are deleted
- Journal entries go with their job, so an unfinished run's outlive every retention
- Events past their queue's `retention` that no pending wait names are deleted, since an event can come before its wait and belongs to no run
- Each log partition whose newest entry passes its stream's `retention` is detached `CONCURRENTLY` and dropped
- No extension removes rows by age on PostgreSQL 19, and detaching under reading refused no read

Polling:
- Movers poll each source, and each home's workers poll the home, with no `LISTEN`
- `LISTEN` fails through every vendor's transaction-mode pooler, and a committing transaction that issued `NOTIFY` takes a database-wide lock until after commit
- Plans placing a polled database on a scale-to-zero form state the compute it keeps awake per compute
- Databases of one Neon project share one compute, since Neon bills compute and suspends it after five minutes with no query

## [10]-[STREAMS]

### [10.1]-[LOG]

Each stream is a log in a database of its own on the environment's PostgreSQL instance:
- Apps holding a PostgreSQL request send through their outbox, and apps holding none send into the stream's intake
- Movers give each intake entry its position under the stream's head row lock, in order of send time
- Logs are partitioned by `(stream, position)` in ranges of the head row's `width`, 200,000 positions, the next 3 attached ahead
- Each worker reads as group `<app>/<name>` past its kept position, `<app>` being the stream record's `APP` and `<name>` the worker's
- Replicas of a worker share its group, and one holder reads under the group's token and deadline in the stream's database
- `concurrency` above one on a stream worker is refused, and each worker reads one stream or one queue
- Stream workers that state no `from` begin at `'start'`, the first kept entry, since a web process can send before a new group exists
- `from` acts once, at its group's first claim, and a later change of it moves no group's position

### [10.2]-[READING]

Groups hold their cursor by the group lease, and each entry a handler receives by a delivery token of its own:
- `zirbana.claim(stream, group, from_start, lease)` makes the group's row at its start and takes a new token where none holds or it lapsed
- Claims record the reach the last holder left, and the new holder reads one entry at a time until past it
- Single reads charge a crash to the entry that caused it
- `zirbana.hand(stream, group, token, want, done, from, lease, size)` completes every entry below `want`, where `done` is the delivery of entry `want - 1`
- It returns up to `size` entries from `from`, at most `work_mem` of them by stored size and at least one
- It keeps the last position returned as the reach, and renews the group
- It counts a delivery of the kept entry where `from` is the kept position, and every later entry of the window holds attempt 1, since no handler saw it
- Each entry's delivery is `md5(<token>/<position>/<attempt>)` as a uuid, under the attempt it holds in that window
- `hand` commits with `synchronous_commit` off, since a lost commit replays completed entries and never skips one
- `zirbana.renew(stream, group, token, lease, want, done)` renews the group and completes below `want`, or releases it
- `zirbana.park(stream, group, token, position, delivery, cause)` writes the entry dead and moves past it in one durable commit
- Every completion, park, and retry checks the group's token and deadline, the position, and the entry's delivery, and raises `ZW001` on any other

Each handler attempt holds a delivery no other attempt holds:
- Holders hand entries in order to one handler, so no entry past a failing one reached a handler, and its re-read repeats a delivery no handler held
- Retries raise the kept entry's count, so its next delivery differs from its last
- Claims draw a new token, so every delivery of the last holder is refused
- Trial windows gave each of 200,000 positions its own delivery, refused a completion and a park by an earlier delivery, and refused the lapsed holder
- Derivation costs the server microseconds an entry, which a window of 500 spends inside one round trip

Windows:
- `from` is one past the reach for a read ahead, and the retried entry for a retry, which reads a window from it again
- Cores keep one read in flight while their handler works the window before it
- Each read asks for what its handler finishes in the time the previous read took, by the handler's busy time, and one where nothing is measured
- Windows so hold what a handler takes in one round trip, the least that leaves it never idle, so a crash replays the fewest entries alone
- `size` binds in catch-up alone, the core's 500, since at the head a window holds what arrived during one read
- One entry per round trip held at most 1,000 entries a second at 1 ms and 200 at 5 ms, where windows of 500 held over 200,000 at 1 ms

### [10.3]-[OUTCOMES]

Retry and dead entries:
- Retries of an entry hold the group's position, and read a window from that entry again after its stated delay or the backoff
- Failures without retry, and retries past `attempts`, are written by `zirbana.park` as a dead job of the stream in the stream's database
- Parked entries name their group, position, and cause, are kept for the stream's `retention`, and the group moves past them
- Timeouts, crashes, and shutdowns past grace each count one attempt, so an entry that kills its process reaches its dead place
- Next holders hand each entry up to the reach alone, once the group's lease lapses or is released
- Effects reach the handler's own database outside the position's transaction, so delivery is at least once
- Handlers deduplicate by their envelope's id

Stream envelope ids are `md5("<send id>/<group>")` as a uuid, the log keeping each send's id. Deliveries are each entry attempt's, and times the entry's. Stream handlers' context holds `id`, `delivery`, `attempt`, and `key`, and no `step`, `sleep`, or `wait`, since a suspension would hold the group, and durable work a stream starts is a `send` to a queue.

### [10.4]-[BOUNDS]

- `retention` is the one word bounding a stream
- Streams of one instance share a quarter of its free storage at apply evenly, recorded in each head row
- Free storage is its volume's free space on a machine, and its vendor's storage quota less its use on a hosted form
- Plans print each stream's allocation with its time to fill at 1, 10, and 100 entries a second
- `serves` gives a stream its own instance's quarter whole
- Movers attaching a partition past the allocation drop the oldest, counting its unread entries in the stream's `dropped` metric
- `dropped` holds an alert
- Positions a group's read skips, dropped before it read them, count in that group's `dropped` metric at the read that meets the gap
- Workers lagging past retention or the allocation lose the entries they did not read
- Refusing new entries at a bound would move a transactional sender's bytes into its outbox on the same volume
- Kafka, NATS, and Valkey each bound a log by size beside age, and the mover as the log's one writer holds the allocation to within one partition

## [11]-[MOVEMENT]

Movers move a stream into an analytical database where its app's `clickhouse()` request lists it under `streams`:
- `streams` holds stream requests of its own app, printed by key, and a stream listed by more requests moves into each
- Table is the stream's key in the request's database, a ClickHouse identifier with no quoting
- Derived tables are `(position UInt64, at DateTime64(6, 'UTC'), payload JSON) ENGINE = MergeTree ORDER BY at`, made by the member's share procedure
- `JSON` keeps each path of an entry as a column, where `String` parses at each query, `Variant(JSON, String)` holds an object as text, and `Dynamic` loses its keys
- Stated tables are tables of the request's `structure` named by a moved key, and replace the derived one
- Request with no `structure` holds derived tables alone, and its plan reads no SQL
- Plans print each table as `derived` or `stated`
- Plans refuse a stated table lacking `position`, `at`, or `payload`, or typing `position` other than `UInt64` or `at` other than `DateTime64(6, 'UTC')`
- Plans refuse a stated table holding `position` `EPHEMERAL`, since the stored position alone keeps each entry once past the deduplication window
- `position` and `at` take fixed types, since ClickHouse wraps a position too wide for `UInt8` and truncates a time in silence
- Inserts name `position`, `at`, and `payload`, so an `EPHEMERAL` `payload` feeds `DEFAULT` columns and stores no JSON
- Each movement reads as group `<app>.<key>` of its request, which no worker's group `<app>/<name>` can equal
- Switch to a stated table holds the group and renames the derived table `<key>_derived`
- It copies those rows through the stated table's defaults under one token, and resumes
- `<key>_derived` is kept until `zirbana delete`, and a stated table of that name is refused
- Stated table leaving the `structure` while its stream stays under `streams` is refused, since its kept columns cannot rebuild a derived `payload`
- ClickPipes, `MaterializedPostgreSQL`, and a refreshable view over `postgresql()` move nothing
- ClickPipes runs at ClickHouse Cloud alone over a replication slot, `MaterializedPostgreSQL` is experimental, and the view keeps no position

Each pass of a movement:
- Once a second it reads every entry past the kept position up to 200,000, or exactly to the reach where the position lies at or below it
- It commits the reach with the window's first and last positions durably, then inserts the window as one synchronous block
- Its `insert_deduplication_token` is `<stream>/<group>/<first>-<last>` from those recorded positions, so a window retention thinned keeps its token
- It completes the window at its next read, so a replay names the same positions and ClickHouse drops the block
- Replayed windows first read which of their positions the table holds, bounded by the window's least and greatest `at`, which a table's `at` order prunes
- They then insert the others alone
- One refused row refuses its block, so a refused window is halved until each refused entry stands alone
- Each refused entry is parked naming its group, its position, and ClickHouse's error
- Derived table refuses an entry whose JSON is no object
- Movement is the mover's alone, since an awaited insert per entry held 17 entries a second and a window of 500 per handler made a part per window

Deduplication:
- Every table and view target deduplicates by the member's `non_replicated_deduplication_window`, set on the server's `merge_tree` configuration
- Dependent view targets deduplicate by their own window, so every target of the member takes one
- Under a cluster `replicated_deduplication_window` keeps its default of 10,000 blocks within an hour of the newest record
- Hosted ClickHouse creates every `MergeTree` as SharedMergeTree, so derived and stated tables are the same under every form
- Every table stores each entry once under every replay, since the replay reads the positions already held
- Replays wait out the group's lease, so lag peaks at one lease after a crash

## [12]-[LIMITS]

Where separate requests share a server, a limit, or a failure under this form:

| [INDEX] | [SHARING]                    | [BOUND]                                             | [HOLDS]                       |
| :-----: | :--------------------------- | :-------------------------------------------------- | :---------------------------- |
|  [01]   | App data and its queues      | None, both are the app's                            | Taken on purpose              |
|  [02]   | Sender's outbox, home intake | Sender's long transaction, its own outbox dead rows | Its own sends alone slow      |
|  [03]   | Databases of one instance    | Connections and temporary files per role            | Placement, printed by plan    |
|  [04]   | Stream and its instance      | Derived byte allocation of its one writer           | Disk, `serves` splits rest    |
|  [05]   | Transfers of an environment  | One task and connection per database, deadlines     | Mover crash pauses, `keep` up |

- Databases of one instance share disk, WAL, and a crash, which no PostgreSQL setting bounds
- Sends join their sender's transaction only in one database, so a queue holding that promise shares its dead rows with the data it commits beside
- One app's long transaction slows its own queues alone, since a transaction holds back removal of dead rows in its own database
- Every effect a handler commits with its completion sits in one PostgreSQL database of the receiving app
- Effects outside PostgreSQL (a TigerBeetle transfer) take `ctx.key(name)` as their idempotency key, which a repeat after a crash derives again
- Such an effect holds at least once, and its own id fences a stale lease
- Stream writes fit one PostgreSQL primary, and `serves` buys a machine of its own
