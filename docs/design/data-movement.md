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
- That refusal reads each vendor's majors at plan time through its generated client, from its API where it answers them, else its spec's list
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
- Catalog pins name Docker Hub for ClickHouse's `clickhouse/clickhouse-server`, which neither GHCR nor ECR Public holds, and for the PostgreSQL image's route after GHCR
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

Backup is no app request and no row: each form of a stateful member states how it backs up, and every named environment holding one backs up, where `local` and preview copies hold no backup, their data serving one session or pull request.

Target:
- `backup` takes one object storage form: `aws.s3()`, `google.storage()`, `azure.blob()`, `backblaze.b2()`, `cloudflare.r2()`, or `bucket` passed uncalled for the environment's self-hosted store
- Unstated `backup` is the state vendor's object storage, in the account and under the credential holding stored state, adding no vendor or credential
- Target is the bucket `<backend>-<environment>-backup`, a vendor object of its environment's unit, unless the stated form names its bucket by position
- S3, Cloud Storage, and B2 names span every account, so apply refuses a derived name another account holds by name, and a stated bucket replaces it
- Target sits nearest its machines as its vendor places one: an S3, Cloud Storage, or Azure region, an R2 location hint, a B2 account's region
- R2 calls a location hint a best effort, so `plan` prints each target's placement as its vendor answers it, and `residency` binds by jurisdiction alone
- Self-hosted targets share their environment's machines, which `plan` prints beside their protection
- Horizon is 7 days, and `horizon` of the form value raises it
- One key writes the target, holding no bypass of its protection, so a machine holding production destroys nothing the protection holds

Each vendor holds the target's history by its own mechanism, and `plan` prints each target's protection as its vendor gives it:

| [INDEX] | [FORM]             | [PROTECTION]                                                                             |
| :-----: | :----------------- | :--------------------------------------------------------------------------------------- |
|  [01]   | `aws.s3()`         | Versioning, and an Object Lock default retention in governance mode                      |
|  [02]   | `google.storage()` | Versioning, and a bucket retention policy                                                |
|  [03]   | `azure.blob()`     | Versioning, and a default version-level time-based immutability policy on its container  |
|  [04]   | `backblaze.b2()`   | Versioning, and a default object lock in governance mode                                 |
|  [05]   | Self-hosted store  | Its member's versioning and object lock in governance mode, SeaweedFS's and RustFS's own |
|  [06]   | `cloudflare.r2()`  | Bucket lock rule of condition `Age` on each prefix written once                          |

Lock length:
- Locks hold each object from its write for the horizon, the longest chain a generation of the environment reads, and 2 days
- Chains are one day where pgBackRest takes a daily full backup, and 7 days where ClickHouse's incrementals read their chain's full one
- So a chain's full backup stays locked while every generation within the horizon reads it, and the 2 days cover a day's upload and archive lag
- Expiry removes an object only a day past its lock, so no target refuses an expiry's delete, Azure's immutability among them
- Each bucket pass copies again each key whose newest copy would leave its lock within a day, so every listing inside the horizon reads locked copies

Versioned targets:
- Overwrites and deletes keep each earlier version, and the lock holds every version, so pgBackRest rewrites its info files freely
- Cloud Storage makes a retained live object noncurrent on an overwrite where its bucket holds versioning, so its retention policy refuses no rewrite
- Every object carries `Content-MD5` or a checksum header, since B2 drops a `PUT` with neither on a locked bucket
- B2 key holding `writeFiles` hides a file by a plain `DELETE` with no `deleteFiles`, and the governance lock keeps each hidden version
- Azure's default policy reaches each version an overwrite makes, and no version written before the policy
- Lifecycle rules, Azure's excepted, delete a noncurrent version the horizon after it turns noncurrent, never a current one, which expiry removes
- Azure's expiry makes a current version previous, and its lifecycle rules skip immutable containers, so maintenance jobs delete previous versions

Targets locked by prefix:
- Whole-bucket R2 lock rules refuse pgBackRest's info file rewrites, so no rule covers a bucket
- R2 keeps no earlier version, since it implements no `GetBucketVersioning`
- Each prefix written once takes its lock once its last write closes: a WAL folder `archive/<stanza>/<major>-<id>/` and `backup/<stanza>/backup.history/` at their creation
- Segments `archive-push` finds already archived with the same checksum pass, so a retried push meets no locked overwrite
- Each backup set's folder, a Valkey or SQLite snapshot, a ClickHouse backup, and a dated copy folder take theirs once complete and verified
- `backup.info`, `archive.info`, and their `.copy` files stay unlocked at their stanza's root
- After each verified set and each `stanza-upgrade`, a copy of both info files is written once under `info/<YYYY-MM-DD>/<instance>/<label>/` and locked
- So a tampered root takes back the newest copy
- Set folders take their lock after the backup alone, since the next backup resumes or removes an unfinished set's folder
- Under R2 each lock rule names its prefix, and a rule leaves once its prefix is empty
- R2's `PUT` of a bucket's lock rules replaces the whole list, so each rule change is an operation of the environment unit, serialized by its claim
- Apply writes a stanza's WAL and history rules at its creation, and `maintain-<environment>` each set's and folder's rule once its verify passes
- So a machine's key writes no rule, and a set waits up to one maintenance run for its rule
- Snapshots, ClickHouse backups, copy folders, and info copies sit under prefixes opening with their date, so one daily rule locks them all
- R2 holds 1,000 rules a bucket, so a finished month's rules of one prefix join into one rule of the month's prefix
- That join holds, since set labels and copy folders open with their date and an `Age` rule counts each object from its own write
- Backblaze B2 is a form of a backup target alone, and of no app's `bucket` and no state
- Check refuses a backend named `b2` or starting `b2-` where B2 holds any of its buckets, naming Backblaze's reserved prefix

Producers write the target through their own driver for its vendor:
- Drivers are pgBackRest's `repo1-type` of `s3`, `gcs`, or `azure`, and ClickHouse's `TO S3` or `TO AzureBlobStorage`, Cloud Storage serving `TO S3` by an HMAC key
- Producers holding no driver for a target write locally, and the engine uploads by the vendor's client: K3s's snapshots to Azure, Valkey's, SQLite's
- Engine uploads go through `aws-sdk-s3` where the target speaks S3, `google-cloud-storage` to Cloud Storage, and `azure_storage_blob` to Azure Blob

Each stateful form backs up so:

| [INDEX] | [FORM]              | [METHOD]                                                                   | [GRANULARITY]                |
| :-----: | :------------------ | :------------------------------------------------------------------------- | :--------------------------- |
|  [01]   | PostgreSQL          | Continuous WAL archive and a daily full backup with `verify` by pgBackRest | Each archived commit         |
|  [02]   | Valkey of `kv()`    | Daily `valkey-cli --rdb` as a user of `-@all +replconf +sync +ping`        | Each daily snapshot          |
|  [03]   | Valkey of `cache()` | None, since a cache holds nothing to keep                                  | None                         |
|  [04]   | ClickHouse          | Daily `BACKUP DATABASE`, incremental on the chain's full one               | Each daily backup            |
|  [05]   | SQLite              | Daily `VACUUM INTO` a new file, then its upload                            | Each daily snapshot          |
|  [06]   | Bucket of any form  | Daily dated pass of the engine's transfer by the maintenance job           | Each daily copy              |
|  [07]   | Hosted PostgreSQL   | Daily `pg_dump -Fc`, beside its vendor's own point in time                 | Vendor's, daily for the dump |
|  [08]   | Composed part       | Daily reflink clone of its volume under a cgroup freeze, then its upload   | Each daily snapshot          |

- Expiry removes a generation only once no kept generation reads it, so a chain's full backup stays while a kept incremental needs it
- Each generation's interval, granularity, and gaps are what its member states, and no member claims another's

PostgreSQL:
- WAL archiving is standing configuration of the instance: an `archive_command`, and pgBackRest inside its image
- `archive_timeout = 60s` switches a segment at least each minute, since PostgreSQL archives completed segments alone, and its upload's lag adds to that
- `plan` prints the archive's lag, its newest archived segment, and each gap of the recoverable interval
- `archive-push-queue-max` is the instance's headroom, so a failing archive drops WAL past it in place of filling the instance's store filesystem
- WAL so dropped breaks point-in-time recovery until the next full backup
- Base backups run from a timer the `supervisor` crate writes per stateful instance, and a `CronJob` under `'cluster'`, since the engine is no resident watcher
- `verify` of pgBackRest runs after each backup, then `expire`, under `expire-auto=n` so no backup expires before its `verify` passes
- `repo1-retention-full-type=time` keeps the lock length and a day, so every object `expire` removes has left its lock
- Under a versioned target the lock and not the key refuses destruction: an `expire` by the bucket's one key hides objects and destroys no version
- Repository settings are `repo-bundle`, `repo-block`, `process-max=4`, and `repo1-cipher-type=aes-256-cbc` with a passphrase sealed in the instance's record
- Bundling took a full of 973 files on B2 from 634 s to 27.7 s
- Release 2.60.1 of pgBackRest accepts 19.0, since its unreleased flag for 19 accepts 19.0's catalog version
- `stanza-create`, `check`, a full backup, `verify`, and a point-in-time restore of 2.60.1 ran on 19.0
- Tampered repositories restore on a versioned target by `--repo=1` and `--repo-target-time` of the newest untampered listing, read through the bucket's versions
- On a target locked by prefix they restore from the newest locked copy of both info files, put back at the stanza's root

Buckets:
- Maintenance job runs one pass of the transfer from each bucket of any form into the target under `buckets/<YYYY-MM-DD>/<bucket>/`
- Each pass writes the keys new or changed since the one before, once, then its listing of each key the source holds with its size, `ETag`, and copy
- Listing written last makes the day's generation, so an interrupted pass writes none, and the next pass copies past what it wrote
- Pages of a source's listing are no snapshot, so a generation's interval is its pass's start and end, which `plan` prints
- Keys a conditional read refuses wait for the next pass, and the listing names the earlier copy it keeps for each
- Restores to a day take each key the newest generation up to that day lists, at the copy it names
- `weed filer.backup` serves no bucket, since its sink records no delete and a mirrored tree is no restore point
- Writer removes no restore point, and expiry alone owns retention

Reporting:
- Each member module reports its recovery interval, granularity, lag, newest generation, lock, and newest tried restore
- `plan` prints those per instance and claims no backend-wide point in time, since separate instances share no instant
- Each stateful instance's member module exports the times of its newest verified generation and tried restore at each scrape, read from its target
- Derived rule per stateful instance pages where either is past 26 hours, or absent, so a backup that stopped running pages as one that failed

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
1. `Fence` of the instance: clients stop, its instance manager holds failover, and server and standbys stop, since pgBackRest restores a stopped server
2. `Copy`: `pgbackrest restore --delta --type=time --target=<time> --target-action=promote` from the newest untampered listing, then the server starts and replays to that time
3. `Verify`: the structure fingerprint against the declaration, printed
4. `Cutover`: its clients start again, every database of the instance at one instant, and each standby is made again from the restored primary

Database restore:
1. `Create` of a side instance, restored to the time, or under a hosted form the vendor's branch at that time
2. `Create` of a new database the engine makes with its own derived settings, grants, and role bounds
3. `Copy` of the database from the side instance by `pg_dump -Fc` and `pg_restore --no-owner --role=<owner>`, so every object is its share owner's
4. `Verify` of the copy's structure fingerprint against the declaration
5. `Cutover`: the app's processes stop, PgBouncer pauses both databases, and `pg_terminate_backend` ends every other session on them, the mover's and relay's among them
6. `ALTER DATABASE … RENAME` then swaps both databases, which it refuses while a session holds either, the old kept as `<name>_before_<time>` until a person drops it
7. `Delete` of the side instance

- Databases restore through a side instance, since pgBackRest restores no database alone and `pg_restore --clean` over a live one keeps objects made after the dump
- Hosted instances restore by their vendor's own point in time, a Neon branch or a Cloud SQL clone at that time, which `Cutover` puts in place of the old
- `--to` takes a time, `latest`, or a release, whose manifest holds its start, and a time outside the horizon is refused naming the oldest instant held
- Preview copies take no restore

What a restore cannot bring back, which its record and its output name:
- It lists, before it acts, the receipts, acknowledgments, and jobs other databases hold of rows it drops
- It reconciles each named queue and relay transfer it crosses with another database or instance, the mover reopening each source from its high-water
- Each home restored to a time takes each row admitted after it again, its handler running again under the queue's at-least-once contract
- Sources restored to a time send nothing twice, since the home's kept receipts drop each repeat
- It lists the external sends it removed (a charge, a mail, a push) and the directory's users made after its time, and writes a record
- No causal order across databases is promised, and a rerun's same ids keep its own resends single
- `zirbana restore <environment> --to <time>` restores every instance of the environment, each by its member's own procedure to that time, its coordinated form

Tried restores:
- Maintenance job restores each instance's newest generation from the target alone by a plain restore, so a tampered set fails here first
- Its restores and every side instance take pgBackRest's `--archive-mode=off`, so no restored server archives into the repository it read
- It replays to the end of the archive, checks that every share's database exists, and runs `pg_amcheck --install-missing --all --heapallindexed --checkunique`
- Valkey's snapshot starts a side instance whose `DBSIZE` matches the key count of the snapshot's own `RESIZEDB` entries
- Buckets' copies restore into a side bucket, each key's size and `ETag` matching its generation's listing
- It records each tried restore in its instance's record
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
- Processes whose values change are replaced at `Cutover`, after `Verify` passes, so none starts against a target that refuses its login
- Failed `Verify` lifts the source's fence, its writes resuming there intact, names each difference, and closes that attempt of operations 3 to 5
- Next windows plan a new attempt of the fence, the copy of the rest, and `Verify`, since the reopened source's writes undo the closed attempt's outcomes
- Outcomes of a move's operations are its recorded phase, so an interrupted move resumes at its first operation with no outcome in its newest attempt
- Diffs that revert the change while its move is unfinished are refused by name

Methods by pair:

| [INDEX] | [PAIR]                                                | [METHOD]                                                                         |
| :-----: | :---------------------------------------------------- | :------------------------------------------------------------------------------- |
|  [01]   | PostgreSQL across machines or `scheduling`, one major | Physical standby, promoted at cutover                                            |
|  [02]   | PostgreSQL to or from a vendor, or across majors      | Logical replication of all tables, sequences carried at cutover                  |
|  [03]   | Valkey between self-hosted servers                    | `REPLICAOF`, `FAILOVER`, and `CLIENT KILL TYPE normal` on the source             |
|  [04]   | Valkey to or from Azure Managed Redis                 | Export and import behind a fence of the request's writes                         |
|  [05]   | ClickHouse on one form                                | Backup of each database, restored at the target                                  |
|  [06]   | ClickHouse to or from ClickHouse Cloud                | `INSERT INTO … SELECT` from `remoteSecure` per table behind the fence            |
|  [07]   | Object storage                                        | Engine's transfer, then one pass behind the fence with each key's writes revoked |
|  [08]   | SQLite and a composed part's volume                   | Folder copied behind a stop, as a one-holder volume moves                        |
|  [09]   | Cache                                                 | None                                                                             |
|  [10]   | ClickHouse                                            | Backup and restore within one form, table copy between a server and its vendor   |
|  [11]   | SQLite or composed part volume                        | Volume copied behind a stop of every process holding it                          |

Rules:
- Logical moves publish `FOR ALL TABLES, ALL SEQUENCES` where the source runs 19 or later, and `FOR ALL TABLES` on an older source, whose grammar holds no `ALL SEQUENCES`
- Logical moves carry sequences by `REFRESH SEQUENCES` at cutover where source and target both run 19 or later, since sequence replication needs a publisher of 19
- Any other pair reads each sequence's `last_value` and `is_called` from the sequence itself inside the fence and takes `setval(<sequence>, <last_value>, <is_called>)`
- `pg_sequences` holds no `is_called` and a null `last_value` for a sequence never read, so no pair reads it there, and an older subscriber drops a publication's sequences without a word
- Enabling logical decoding at a vendor that restarts its compute for it (Cloud SQL's `cloudsql.logical_decoding`) runs inside the window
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

Object storage moves by the engine's own transfer, one form for every pair of object storage forms, and for the daily copy of every bucket into its target:
- Every call goes through `aws-sdk-s3` with typed conditional calls, as every other object call of the engine
- `google.storage()` and `azure.blob()` buckets take those calls through the S3 front serving their apps, which keeps each object's S3 `ETag` and part sizes
- Backup targets of either form take the pass's writes through their vendor's client, each object keeping its source's `ETag` and part sizes in metadata
- Pass lists source and target with `ListObjectsV2` and walks both lists once together, in S3 byte order
- Pass refuses a listing whose keys do not rise
- Each listing splits into ranges at keys of the pass before, one range per processor of the job's machine
- Key is copied where the target lacks it, its size or `ETag` differs, or the source's `Last-Modified` is not 2 s before the target's
- Locked buckets' keys never change, so a key the target holds at its source's size and `ETag` is never copied again, and no pass meets the target's lock
- Each `Last-Modified` is read against its own server's `Date`, and 2 s are the whole seconds of both `Date` headers
- Key the target holds and the source lacks is deleted at the target
- Every read carries `If-Match` of the listed `ETag`, and a key answering 412 waits for the next pass
- Object is copied part for part as the source stores it, so the target's `ETag` equals the source's
- Every form's `ETag` of an unencrypted object is its MD5 for one part, and the MD5 of its parts' MD5s and their count for more, so equal parts repeat it
- Single part is one `PutObject` whose `Content-MD5` is its `ETag` where that is 32 hex digits, else the MD5 of a first read
- Multipart object takes `x-amz-mp-parts-count` from `HeadObject ?partNumber=1`, and each part streams once from `GetObject ?partNumber` into `UploadPart`
- Each part's MD5 is taken as it streams, and an answered part `ETag` other than it, or a completed `ETag` other than the source's, retries the key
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
- Under `'cluster'` a restart or image of one major updates standbys first, and the primary switches over to an updated standby inside the window
- Major upgrades convert the primary alone by `pg_upgrade` under its writes' pause, and each standby is made again from it, following no other major
- While a logical move waits, a release that changes its source's structure is refused by name
- `local` and preview copies run each at the apply, since their parts serve the session or pull request that made them

Hosted forms hold the window by their vendor's own update calls:

| [INDEX] | [FORM]              | [WINDOW_WRITTEN]                               | [UPDATE_STARTED_BY_THE_ENGINE]                               |
| :-----: | :------------------ | :--------------------------------------------- | :----------------------------------------------------------- |
|  [01]   | `neon.postgres()`   | `maintenance_window`, on a plan holding one    | `restartProjectEndpoint` of each endpoint, inside the window |
|  [02]   | `aiven.cache()`     | `maintenance.dow` and `maintenance.time`       | `ServiceMaintenanceStart`, at the window's hour              |
|  [03]   | `google.postgres()` | `settings.maintenanceWindow`, `day` and `hour` | `rescheduleMaintenance` to `IMMEDIATE`, at the window's hour |
|  [04]   | `azure.redis()`     | Scheduled maintenance windows of the cache     | None, Azure updating inside the windows written              |

- Neon's `maintenance_window` holds `weekdays` as 1 to 7 from Monday, and `start_time` and `end_time` as UTC `HH:MM`
- Neon's Free plan holds no window: Neon schedules each update, posting it a day ahead as `maintenance_scheduled_for`, and a restarted compute takes it at once
- So under a project whose `owner.subscription_type` is `free_v2` or `free_v3`, the engine writes no window and restarts each endpoint at the window's hour before that time
- Relay reads `maintenance_scheduled_for` each hour and dispatches the release job at that hour, since a daily run misses a notice posted a day ahead
- Azure Managed Redis takes windows of 4 hours or more on 2 days a week or more, so each weekday of the window opens one, 2 days at least
- ClickHouse Cloud holds an upgrade window on its Enterprise plan alone, so `clickhousecloud.service()` writes none, and the drift issue names each upgrade it posts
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
|  [05]   | Lock refuses a pgBackRest write          | Backup, `expire`, and a killed backup's rerun under R2's and Cloud Storage's locks   |
|  [06]   | Locked info copy restores nothing        | Overwrite both info files on R2: the newest locked copy restores to a time           |
|  [07]   | Neon's branch at a time misses           | `POST /projects/{id}/branches` with `parent_timestamp`, then dump and swap           |
|  [08]   | Free plan updates outside the window     | Neon Free project restarted at the window's hour: `maintenance_scheduled_for` clears |
|  [09]   | Tried restore overruns a runner          | Generation past a runner's free disk restores on a machine made for it               |
