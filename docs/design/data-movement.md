# [DATA_MOVEMENT]

How stored data is kept and carried: versions and major upgrades, backups, restores to a time, moves across machines and forms, the engine's object transfer, and the window that operations pausing writes wait for.

## [01]-[VERSIONS]

Parts default to newest, and this product upgrades their stored data:
- Newest is the version the catalog of the installed release of this product names, so a part rises when a project raises this product
- Resolving makes no network call
- Minor releases arrive with a release of this product
- Catalog names a prerelease of a part that stores data where one is the newest
- PostgreSQL's default major is 19

Majors:
- Major release of a part that stores data is held until a writer states it as `major` of an instance
- `major` is the one place consumer code names a version, as `instance(postgres, '<name>', { major: 19 })`
- Instance keeps the major it was created with
- When the catalog's major moves past an instance's, the instance keeps its recorded major, and every plan prints both until a writer raises `major`
- `major` is a whole number from 1 to 65535, `NonZero<u16>`, since no major is zero
- Major the catalog does not name, its newest or one it keeps an image of, is refused at planning
- Instance holding an older major runs on the catalog's kept image of that major
- Hosted form takes `major` of its instance and serves that major where its vendor serves it
- Major its vendor does not serve is refused as a conflict of fact, naming the majors the vendor serves
- That refusal reads the majors each vendor serves from the vendor's API through its generated client at plan time
- Company holding 19 so moves to `neon.postgres()` with its hold kept, since Neon serves 19

Pins:
- Each member pins its image by digest as a typed constant of its member module, which `cargo xtask bump` rewrites
- Pin, a member's or a base's, names the first registry where the project publishes the same `linux/amd64` and `linux/arm64` manifests
- Bump reads both platforms' digests from each registry and refuses a pin where they differ
- Index can differ while its platform manifests match: Traefik's on Docker Hub alone adds riscv64

Registries in the order a pin takes them:

| [INDEX] | [REGISTRY]                | [PINS]                                                               |
| :-----: | :------------------------ | :------------------------------------------------------------------- |
|  [01]   | GitHub Container Registry | RustFS, SeaweedFS, Valkey, `uv`, the file server                     |
|  [02]   | Quay                      | `curl`                                                               |
|  [03]   | ECR Public                | PostgreSQL image's base, and copies of the official images bases use |
|  [04]   | Project's own registry    | MCR for .NET, where the project publishes on no other                |
|  [05]   | Docker Hub                | Only where no other registry holds the same digests                  |

Catalog pulls send no credential, so each counts against the pulling daemon's own address:
- Docker Hub allows 100 per IPv4 address or IPv6 /64 each six hours, a Personal account 200 across every address it signs, and counts no `HEAD`
- ECR Public allows 1 unauthenticated pull a second and 500 GB a month
- GHCR and Quay publish no pull-count window
- Pull by digest of an image a daemon holds counts nothing
- No catalog pin names Docker Hub but the PostgreSQL image's route after GHCR
- `postgres:19` exists outside Docker Hub only on `public.ecr.aws` and `mirror.gcr.io`

## [02]-[UPGRADES]

PostgreSQL's major changes its data directory's format, so each form of a stateful member states how its stored data is converted, and the engine runs that conversion:
- Major upgrade without a tried restore of the newest full backup or the one before it is refused
- Window can fall between a full backup and its tried restore, so the one before counts
- CloudNativePG calls an in-place upgrade an exceptional operation that carries inherent risks and recommends a full backup first
- Catalog keeps an image of each major it can upgrade from, since a conversion needs the old major's programs and extension files
- Kept images are the one exception to the rule that no code serves an older version
- Each kept image is the member's own, since pgautoupgrade publishes old-major builds with no extension libraries
- NixOS sets its major explicitly and never floats it, which is what held means here

PostgreSQL:
- Server's own `pg_upgrade --swap --jobs --sync-method=fsync` runs in a one-off container, and no outside upgrade image is used
- New major is never started unless `pg_upgrade` exited 0, since one a kill left starts and serves empty tables
- Old folder holding `global/pg_control.old` after a failed run is restored by pgBackRest `--delta` from its backup, and the new major is made again by `initdb` before the rerun
- Old folder without `global/pg_control.old` is intact, and the new major alone is made again
- `pg_upgrade` to 19 keeps optimizer statistics
- `pg_upgrade` to 19 refuses a cluster with btree_gist indexes on `inet` or `cidr`, or with CR or LF in a name
- Procedure refuses such an instance by name before it stops anything
- Full-text, `pg_trgm`, and `fuzzystrmatch` indexes need a reindex after an upgrade to 19, and the procedure runs it
- One machine has no failover, so a major upgrade there holds that part's writes under PgBouncer `PAUSE` inside the window while `pg_upgrade` runs
- Apply after the merge runs `pg_upgrade --check --swap` against the running server, so the window starts no conversion that check refuses

## [03]-[BACKUP]

Backup is no app request and no row: each form of a stateful member states how it backs up, and every environment holding one backs up.

Target:
- `backup` takes one object storage form: `aws.s3()`, `google.storage()`, `azure.blob()`, `backblaze.b2()`, `cloudflare.r2()`, or `bucket` passed uncalled for the environment's self-hosted store
- Unstated `backup` is the state vendor's object storage, in the account and under the credential holding stored state, adding no vendor or credential
- Target is the bucket `<backend>-<environment>-backup`, a vendor object of its environment's unit, unless the stated form names its bucket by position
- S3, Cloud Storage, and B2 names span every account, so apply refuses a derived name another account holds by name, and a stated bucket replaces it
- Target sits in its environment's machines' location
- Self-hosted targets share their environment's machines, which `plan` prints beside their protection
- Horizon is 7 days, and `horizon` of the form value raises it
- One key writes the target, holding no bypass of its protection, so a machine holding production destroys nothing the protection holds

Each vendor holds the target's history by its own mechanism, and `plan` prints each target's protection as its vendor gives it:

| [INDEX] | [FORM]             | [PROTECTION]                                                                             | [HELD_FOR]             |
| :-----: | :----------------- | :--------------------------------------------------------------------------------------- | :--------------------- |
|  [01]   | `aws.s3()`         | Versioning, and an Object Lock default retention in governance mode                      | Horizon plus 2 days    |
|  [02]   | `azure.blob()`     | Versioning, and a default version-level time-based immutability policy on its container  | Horizon plus 2 days    |
|  [03]   | `backblaze.b2()`   | Versioning, and a default object lock in governance mode                                 | Horizon plus 2 days    |
|  [04]   | Self-hosted store  | Its member's versioning and object lock in governance mode, SeaweedFS's and RustFS's own | Horizon plus 2 days    |
|  [05]   | `google.storage()` | Object Retention Lock, `Unlocked`, on each object of a prefix written once               | Horizon from its write |
|  [06]   | `cloudflare.r2()`  | Bucket lock rule of condition `Age` on each prefix written once                          | Horizon from its write |

Versioned targets:
- Overwrites and deletes keep each earlier version, and the lock holds every version, so pgBackRest rewrites its info files freely
- Every object carries `Content-MD5` or a checksum header, since B2 drops a `PUT` with neither on a locked bucket
- B2 key holding `writeFiles` hides a file by a plain `DELETE` with no `deleteFiles`, and the governance lock keeps each hidden version
- Azure's default policy reaches each version an overwrite makes, and no version written before the policy
- Lifecycle rule deletes a version a day after its lock ends

Targets locked by prefix:
- Cloud Storage's bucket retention policy and a whole-bucket R2 lock rule refuse pgBackRest's info file rewrites, so neither covers a bucket
- R2 keeps no earlier version, since it implements no `GetBucketVersioning`
- Each prefix written once takes its lock once its last write closes: a WAL folder `archive/<stanza>/<major>-<id>/` and `backup/<stanza>/backup.history/` at their creation
- Each backup set's folder, a Valkey or SQLite snapshot, a ClickHouse backup, and a dated copy folder take theirs once complete and verified
- `backup.info`, `archive.info`, and their `.copy` files stay unlocked at their stanza's root
- After each verified set, a copy of both info files is written once under `info/<label>/` and locked as a set, so a tampered root takes back the newest copy
- Repositories set `resume=n`, since a resumable backup rewrites `backup.manifest.copy` in its set's folder, which a lock refuses
- Set folders take their lock after the backup alone, since the next backup removes an unfinished set's folder
- Under Cloud Storage the engine sets each object's `retainUntilTime` to the horizon past its write, on a bucket made with object retention enabled
- Under R2 each lock rule names its prefix, and a rule leaves once its prefix is empty
- R2 holds 1,000 rules a bucket, so a finished month's rules of one folder join into one rule of the month's prefix
- That join holds, since set labels and copy folders open with their date and an `Age` rule counts each object from its own write
- Lock lengths equal the horizon, since pgBackRest's `expire` removes only what is older than the horizon and a delete under a lock fails
- Further targets are verified copies, never a second repository, since `archive-push` with an unreachable second repository exited 104 and left `.ready` files filling `pg_wal`
- Copied generations count once its full set, manifest, and every WAL segment it needs are copied and `pgbackrest --repo=2 verify` passes against the copy
- Backblaze B2 is a form of a backup target alone, and of no app's `bucket` and no state
- Check refuses a backend named `b2` or starting `b2-` where B2 holds any of its buckets, naming Backblaze's reserved prefix

Each stateful form backs up so:

| [INDEX] | [FORM]              | [METHOD]                                                                   | [GRANULARITY]                |
| :-----: | :------------------ | :------------------------------------------------------------------------- | :--------------------------- |
|  [01]   | PostgreSQL          | Continuous WAL archive and a daily full backup with `verify` by pgBackRest | Each archived commit         |
|  [02]   | Valkey of `kv()`    | Daily `valkey-cli --rdb` as a user of `-@all +replconf +sync +ping`        | Each daily snapshot          |
|  [03]   | Valkey of `cache()` | None, since a cache holds nothing to keep                                  | None                         |
|  [04]   | ClickHouse          | Daily `BACKUP DATABASE … TO S3`, incremental on the chain's full one       | Each daily backup            |
|  [05]   | SQLite              | Daily `VACUUM INTO` a new file, then its upload                            | Each daily snapshot          |
|  [06]   | Bucket of any form  | Daily dated pass of the engine's transfer by the maintenance job           | Each daily copy              |
|  [07]   | Hosted PostgreSQL   | Daily `pg_dump -Fc`, beside its vendor's own point in time                 | Vendor's, daily for the dump |

- Expiry removes a generation only once no kept generation reads it, so a chain's full backup stays while a kept incremental needs it
- Each generation's interval, granularity, and gaps are what its member states, and no member claims another's

PostgreSQL:
- WAL archiving is standing configuration of the instance: an `archive_command`, and pgBackRest inside its image
- `archive_timeout = 60s` switches a segment at least each minute, since PostgreSQL archives completed segments alone, and its upload's lag adds to that
- `plan` prints the archive's lag, its newest archived segment, and each gap of the recoverable interval
- `archive-push-queue-max` is the instance's headroom, so a failing archive drops WAL past it in place of filling the instance's store filesystem
- WAL so dropped breaks point-in-time recovery until the next full backup
- Base backups run from a timer the `supervisor` crate writes per stateful instance, and a `CronJob` under `'cluster'`, since the engine is no resident watcher
- `verify` of pgBackRest runs after each backup, and `expire` after each with `repo1-retention-full-type=time`, the horizon in days
- Under a versioned target the lock and not the key refuses destruction: an `expire` by the bucket's one key hides objects and destroys no version
- Repository settings are `repo-bundle`, `repo-block`, `resume=n`, `process-max=4`, and `repo1-cipher-type=aes-256-cbc` with a passphrase sealed in the instance's record
- Bundling took a full of 973 files on B2 from 634 s to 27.7 s
- Release 2.60.1 of pgBackRest accepts 19.0, since its unreleased flag for 19 accepts 19.0's catalog version
- `stanza-create`, `check`, a full backup, `verify`, and a point-in-time restore of 2.60.1 ran on 19.0
- Tampered repositories restore on a versioned target by `--repo-target-time` of the newest untampered listing, read through the bucket's versions
- On a target locked by prefix they restore from the newest locked copy of both info files, put back at the stanza's root

Buckets:
- Maintenance job runs one pass of the transfer from each bucket, SeaweedFS, RustFS, or hosted, into the target under `buckets/<bucket>/<YYYY-MM-DD>/`
- Each pass writes the keys new or changed since the one before, once, and a listing of every key the source holds
- Restores to a day take each key the newest listing up to that day holds, at its newest copy up to that day
- `weed filer.backup` serves no bucket, since its sink records no delete and a mirrored tree is no restore point
- Writer removes no restore point, and expiry alone owns retention

Reporting:
- Each member module reports its recovery interval, granularity, lag, newest generation, lock, verified copies, and newest tried restore
- `plan` prints those per instance and claims no backend-wide point in time, since separate instances share no instant
- Each stateful instance exports `zirbana_backup_age_seconds` at each backup, and `zirbana_restore_tried_age_seconds` at each tried restore, to its environment's metric store
- Derived rule per stateful instance pages above 26 hours of either age

## [04]-[RESTORE]

Every app's databases on one instance share its disk, WAL, restore point, and crash, which the plan prints beside each request the instance holds, and an instance with `serves` splits them.

Restores are acts, each planned as operations of the restored address with cause `Restored { to }`:
- Each instance restores by its member's own procedure, to its member's granularity, which the plan prints before it acts
- PostgreSQL's procedures follow, and Valkey, ClickHouse, SQLite, and buckets each restore by their member's own

PostgreSQL's restores:

| [INDEX] | [COMMAND]                                               | [RESTORES]                                      |
| :-----: | :------------------------------------------------------ | :---------------------------------------------- |
|  [01]   | `zirbana restore <environment> <instance> --to <time>`  | Instance in place, by pgBackRest's `--delta`    |
|  [02]   | `zirbana restore <environment> <app>.<key> --to <time>` | One database through an instance beside its own |

Instance restore:
1. `Fence` of the instance: its clients stop
2. `Copy`: `pgbackrest restore --delta --type=time --target-action=promote` from the newest untampered listing
3. `Verify`: the structure fingerprint against the declaration, printed
4. `Cutover`: its clients start again, every database of the instance at one instant

Database restore:
1. `Create` of a side instance, restored to the time, or under a hosted form the vendor's branch at that time
2. `Create` of a new database the engine makes with its own derived settings, grants, and role bounds
3. `Copy` of the database from the side instance by `pg_dump -Fc` and `pg_restore`
4. `Verify` of the copy's structure fingerprint against the declaration
5. `Cutover`: the app's processes stop while `ALTER DATABASE … RENAME` swaps both databases, the old kept as `<name>_before_<time>` until a person drops it
6. `Delete` of the side instance

- Databases restore through a side instance, since pgBackRest restores no database alone and `pg_restore --clean` over a live one keeps objects made after the dump
- `--to` takes a time, `latest`, or a release, whose manifest holds its start, and a time outside the horizon is refused naming the oldest instant held
- Preview copies take no restore

What a restore cannot bring back, which its record and its output name:
- It lists, before it acts, the receipts, acknowledgments, and jobs other databases hold of rows it drops
- It reconciles each named queue and relay transfer it crosses with another database or instance, the mover reopening each source from its high-water
- Each home restored to a time takes each row admitted after it again, its handler running again under the queue's at-least-once contract
- Sources restored to a time send nothing twice, since the home's kept receipts drop each repeat
- It lists the external sends it removed (a charge, a mail, a push) and the directory's users made after its time, and writes a record
- No causal order across databases is promised, and a rerun's same ids keep its own resends single
- Restore of every database of an environment to one point is the coordinated form

Tried restores:
- Maintenance job restores each instance's newest generation from the target alone by a plain restore, so a tampered set fails here first
- It replays to the end of the archive, checks that every share's database exists, and runs `pg_amcheck --install-missing --all --heapallindexed --checkunique`
- Valkey's snapshot starts a side instance whose `DBSIZE` matches the count the backup recorded, and a bucket's copy is listed against the source's count
- It records each tried restore in its instance's record, and alternates between targets
- It runs on a hosted runner where the environment states no `residency` and the generation's size and WAL fit the free disk `df` reads
- Else it runs on an expiring machine of the environment's machine vendor in its location, sized from the generation and deleted after
- With owned machines alone it runs on the one with most room, listed as shared
- It never runs on a `github.runner()`, and the plan prices its download

## [05]-[MOVES]

Change of a stateful instance's machine or form is a move the plan derives, shows with its phase, copies at the apply after the merge, and cuts over inside its environment's window, the merge being its consent. No `moves` row, `at`, or migration file exists: such a row restates the diff that already changed the form or machine, and a dated row is a migration file under another name.

Operations of a move, each with cause `Moved { from }`:
1. `Create` of the target, the engine recording source and target apart from later definition changes
2. `Copy`: the initial copy by the pair's method
3. `Fence` of the source's writes at its server: `NOLOGIN` and termination, and PgBouncer `PAUSE`
4. `Copy` of the rest: the stream drained to the fenced source's last write, or one fenced pass of the transfer
5. `Verify` of the target against the fenced source's catalog
6. `Cutover`: connections repoint to the target
7. `Delete`, retiring the source with its volume and backups

- `Create` and the first `Copy` run at the apply after the merge, and operations 3 to 6 wait for the window
- Processes whose values change start against the target's roles, held `NOLOGIN` until `Verify` passes
- Failed `Verify` lifts the source's fence, its writes resuming there intact, names each difference, and fences and verifies again at the next window
- Outcomes of a move's operations are its recorded phase, so an interrupted move resumes at its first operation with no outcome
- Diffs that revert the change while its move is unfinished are refused by name

Methods by pair:

| [INDEX] | [PAIR]                                                | [METHOD]                                                                         |
| :-----: | :---------------------------------------------------- | :------------------------------------------------------------------------------- |
|  [01]   | PostgreSQL across machines or `scheduling`, one major | Physical standby, promoted at cutover                                            |
|  [02]   | PostgreSQL to or from a vendor, or across majors      | Logical replication of all tables and sequences, sequences carried at cutover    |
|  [03]   | Valkey                                                | `REPLICAOF`, `FAILOVER`, and `CLIENT KILL TYPE normal` on the source             |
|  [04]   | Object storage                                        | Engine's transfer, then one pass behind the fence with each key's writes revoked |
|  [05]   | Cache                                                 | None                                                                             |

Rules:
- Logical moves publish `FOR ALL TABLES, ALL SEQUENCES` on the source
- Logical moves carry sequences by `REFRESH SEQUENCES` at cutover where source and target both run 19 or later, since sequence replication needs a publisher of 19
- Any other pair takes `setval` of each of the source's `pg_sequences` inside the fence, since an older subscriber drops the publication's sequences without a word
- Methods derive from the pair alone, and no field states one
- Sources holding a large object, an unlogged table, or a table with no replica identity move by dump and restore in the fence
- Dump and restore pauses writes for the whole copy, which the plan prints with the copy's measured length and each kind that sent it there
- Logical replication is refused where the release also changes structure
- Moves whose every method loses a source record are refused naming each kind, since a form is supported once a move to it keeps every record
- Zitadel's import carries no passkey, so a directory moves only by its PostgreSQL instance, and Neon's subscription dials the source
- Move to a vendor opens the source's port at its machine vendor's firewall to the target region's published addresses for the move's life
- That port serves under a certificate the engine orders
- `zirbana delete <instance>` deletes a retired source only after the target's first tried restore
- It removes a retired R2 source's lock rule before emptying the bucket, since R2 empties no bucket while one stands

Change of a queue's home is a phase of its database's move. The old home stops admitting, and sends there commit into its outbox; every old delivery is fenced, records change, and the mover resumes once the target is verified. The move carries waiting and finished jobs, receipts with their acceptance numbers, the high-water, slots, operations, waits, and events with their ids, since a retry after cutover meets its receipt only where receipts moved.

## [06]-[TRANSFER]

Object storage moves by the engine's own transfer, one form for every pair of SeaweedFS, RustFS, and R2, and for the daily copy of a hosted bucket:
- Every call goes through `aws-sdk-s3` with typed conditional calls, as every other object call of the engine
- Pass lists source and target with `ListObjectsV2` and walks both lists once together, in S3 byte order
- Pass refuses a listing whose keys do not rise
- Each listing splits into ranges at keys of the pass before, one range per processor of the job's machine
- Key is copied where the target lacks it, its size or `ETag` differs, or the source's `Last-Modified` is not 2 s before the target's
- Each `Last-Modified` is read against its own server's `Date`, and 2 s are the whole seconds of both `Date` headers
- Key the target holds and the source lacks is deleted at the target
- Every read carries `If-Match` of the listed `ETag`, and a key answering 412 waits for the next pass
- Object is copied part for part as the source stores it, so the target's `ETag` equals the source's
- Single part is one `PutObject` whose `Content-MD5` is its `ETag` where that is 32 hex digits, else the MD5 of a first read
- Multipart object takes `x-amz-mp-parts-count` from `HeadObject ?partNumber=1`, and each part is read by `partNumber` twice: once for its MD5, once into `UploadPart` with it
- Answered part `ETag` other than the MD5 sent retries the key
- Each copy keeps `Content-Type`, `Cache-Control`, `Content-Disposition`, `Content-Encoding`, `Content-Language`, `Expires`, and every `x-amz-meta-` header, and adds none
- Target's listing is the record of what was copied, and no manifest exists
- Passes run unfenced while each copies fewer bytes than the one before, then one pass runs behind the fence
- Move verifies when a fenced pass finds nothing to copy and nothing to delete, comparing each key's size, `ETag`, and every kept header
- R2 refuses a multipart object whose parts before the last differ in size, so a move into R2 stops before its fence naming each such key
- Move of a locked bucket writes each key once at its target, which the target's lock accepts as each key is new there
- Target lock refusing a pass's write or delete stops the move naming that key
- Each end takes a key pair of the move's own, made as a need's key and removed at the move's end

Where passes run:
- Passes of a move run as the own job `zirbana.move.<hash>` of the engine's copy, between applies, and each apply records its phase
- Its machine holds the source's self-hosted end, else the target's, else is the environment's machine with most free memory
- Under `'cluster'` it runs on the node holding the instance's pod and reaches the instance at its Service
- Self-hosted end on its machine is reached at its loopback port, and a remote end at its `ENDPOINT`
- Plan prints each move's passes, keys and bytes left, the last pass's length as its window of refused writes, and its operations priced at the target
- R2 serves `CopyObject` within one endpoint alone, and a jurisdiction's endpoint reaches no bucket outside it, so no move copies server side
- Neither SeaweedFS nor R2 holds `PutBucketReplication`, and `weed filer.sync` serves SeaweedFS pairs alone

## [07]-[WINDOWS]

One procedure runs every operation that pauses an instance's writes, inside its environment's `window`:
- Pausing operations are a move's fence and cutover, a `major` upgrade, and a recreate a new image, a `postmaster` setting, or an immutable Valkey setting needs
- Valkey takes every other setting by `CONFIG SET` at the apply, `maxmemory` among them
- Each is prepared at the apply after its merge
- Preparing makes and copies a move's target, pulls both images, runs `pg_upgrade --check`, and creates a new container left unstarted
- Release that prepared it ends `released`, and the operation waits recorded with no outcome
- Window is the stated `window`, else the hour of the day the environment's stateful instances took fewest writes
- Writes are counted over the days the metric store holds, up to 28
- Writes are PostgreSQL's `postgresql.operations` of `ins`, `upd`, `del`, and `hot_upd`, Valkey's `redis.commands.processed`, and each other stateful member's write count its member module states
- Derived window is recorded, and every plan of a named environment prints it with its writes and the busiest hour
- Environment with no recorded writes runs each at the apply
- Each pauses at the hour inside the window its own instance took fewest writes
- Relay starts the environment's release job at that hour, which resumes the waiting operation
- Operations whose last hour took more writes than the busiest hour the store holds wait for the window's next hour, and the drift issue names each
- Under `'machine'` a restart and a major upgrade hold writes under PgBouncer `PAUSE`, and a move fences as its method states
- Under `'cluster'` standbys update first, and the primary switches over to an updated standby inside the window
- While a logical move waits, a release that changes its source's structure is refused by name
- `local` and preview copies run each at the apply, since their parts serve the session or pull request that made them

Hosted forms hold the window by their vendor's own update calls:

| [INDEX] | [FORM]            | [WINDOW_WRITTEN]                            | [UPDATE_STARTED_BY_THE_ENGINE]                               |
| :-----: | :---------------- | :------------------------------------------ | :----------------------------------------------------------- |
|  [01]   | `neon.postgres()` | `maintenance_window`, on a plan holding one | `restartProjectEndpoint` of each endpoint, inside the window |
|  [02]   | `aiven.cache()`   | `maintenance.dow` and `maintenance.time`    | `ServiceMaintenanceStart`, at the window's hour              |

- Neon's `maintenance_window` holds `weekdays` as 1 to 7 from Monday, and `start_time` and `end_time` as UTC `HH:MM`
- Neon's Free plan holds no window: Neon schedules each update, posting it a day ahead as `maintenance_scheduled_for`, and a restarted compute takes it at once
- So under a project whose `owner.subscription_type` is `free_v2` or `free_v3`, the engine writes no window and restarts each endpoint at the window's hour before that time
- Aiven can begin an update at any time after its window's start, so the engine starts each pending update itself at the window's hour
- Updates a vendor schedules before any hour of the window are named by the drift issue, with their time
- Operations the engine starts on a hosted instance take the window as on a machine

## [08]-[TRIALS]

| [INDEX] | [RISK]                                   | [TRIAL]                                                                              |
| :-----: | :--------------------------------------- | :----------------------------------------------------------------------------------- |
|  [01]   | Writes between verify and fence are lost | Writes during a move's window each reach the target before `Cutover`                 |
|  [02]   | Failed final verify loses the source     | Corrupted target: its source resumes writes, intact                                  |
|  [03]   | One-database restore loses crossing work | Share restored to a time with a queue to another app: each receipt reconciled        |
|  [04]   | Tampered repository restores nothing     | Overwrite `backup.info` and drop the newest set: `--repo-target-time` restores       |
|  [05]   | Lock refuses a pgBackRest write          | Backup, `expire`, and a killed backup's rerun on R2 and Cloud Storage locks          |
|  [06]   | Locked info copy restores nothing        | Overwrite both info files on R2: the newest locked copy restores to a time           |
|  [07]   | Neon's branch at a time misses           | `POST /projects/{id}/branches` with `parent_timestamp`, then dump and swap           |
|  [08]   | Free plan updates outside the window     | Neon Free project restarted at the window's hour: `maintenance_scheduled_for` clears |
|  [09]   | Tried restore overruns a runner          | Generation past a runner's free disk restores on a machine made for it               |
