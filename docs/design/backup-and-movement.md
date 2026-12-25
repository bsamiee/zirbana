# [BACKUP_AND_MOVEMENT]

Retained copies and transfers preserve data, service identity and access. Today `backups(store)` names the bucket or container that holds logical copies of machine-hosted PostgreSQL databases, including the queues and streams stored in them. Its `schedule` sets the interval and retained archive count per database. The plan and apply report list the covered databases and identify excluded hosted PostgreSQL, durable key-value stores and application buckets. Schedules require at least one eligible database. A bucket alone lets operators list and test earlier archives after a database leaves the definition.

`backup test` restores a retained archive or a live machine-hosted PostgreSQL database into an isolated PostgreSQL instance. It starts that instance with the captured server settings, so preloaded extensions restore. It compares locale, sequence positions and row and large-object counts, reports extension objects and materialized views that differ, then runs PostgreSQL consistency checks. Retained archive trials report the archive UUID used. `backup remove` deletes one archive by its UUID after a review, also one that nobody can read. It refuses an archive that a lock keeps or whose database is protected. The [PostgreSQL package](../../crates/databases/postgres/README.md#02-recovery) also restores an archive beside the original with its owners and grants, names the copy once it is complete, then exchanges both names in one transaction. No command exposes either operation yet. See the [archive](../../crates/storage/backup/README.md) and [deployment](../../crates/infrastructure/deployment/README.md) packages for current operations. The remaining sections describe the target for cross-store recovery and cutover.

## [01]-[BACKUP_POLICY]

`backup` sets the schedule, retention, destination and recovery requirements. A service can override it. Durable production data gets a backup by default. Use independently owned local storage when no destination is stated. Prefer another eligible machine if available and report any shared disk, host or site failure domain. A requirement for an independent copy or locked retention needs an eligible destination. Local sessions and previews can use ephemeral data. Their disposition remains explicit.

Application buckets, deployment state and backup repositories have separate owners, credentials and retention policies. Repositories record format, native source identity, completed copy, timeline or snapshot point and dependencies. A partial copy cannot evict a recoverable one. Schedules run with the data or the hosted controller, independently of the initiating connection.

## [02]-[METHODS]

| [INDEX] | [STORE]                 | [COPY_AND_RECOVERY_BOUNDARY]                                   |
| :-----: | :---------------------- | :------------------------------------------------------------- |
|  [01]   | Self-hosted PostgreSQL  | Physical base and continuous WAL, with logical export option   |
|  [02]   | Hosted PostgreSQL       | Native recovery window and independent logical export          |
|  [03]   | Durable key-value       | RDB, AOF-compatible image or provider snapshot                 |
|  [04]   | ClickHouse              | Native backups with table and shard consistency boundaries     |
|  [05]   | Bucket                  | Manifest of selected keys and versions at a consistent point   |
|  [06]   | Mounted filesystem      | Snapshot with an explicit application consistency level        |
|  [07]   | Embedded database       | Native online backup or application quiesce and file copy      |
|  [08]   | Cache or derived index  | Rebuild from its recorded input                                |
|  [09]   | Work and retained log   | Native store copy with job state, receipts and cursors         |
|  [10]   | Directory and relations | Native export with principals, group and relationship mappings |

SQLite uses its online backup API or an equivalent consistent copy. A filesystem snapshot can capture an intermediate application state. Paginated object listings can observe different states under concurrent writes. Use native versions, a consistent inventory with a change log, or a write fence. ClickHouse exports record source cutoff and position per shard. Read PostgreSQL native recovery windows from the supplier. Retained dumps provide discrete restore points.

Self-hosted PostgreSQL archives WAL with pgBackRest where selected. A continuous recovery interval needs every segment and unexpired base. Report archive lag and gaps, with the most recent confirmed recoverable position. A gap changes the recovery window until a newer recoverable base completes. Retention follows dependency chains through incrementals, archived WAL and timelines. [pgBackRest user guide](https://pgbackrest.org/user-guide.html)

## [03]-[RETENTION_AND_RESTORE]

Write credentials can create archives under their scope. Separate credentials manage retention and recovery. A lock protects the completed archive and dependencies for the requested interval. A mutable backup index needs a format or storage area compatible with the destination policy. Observed lock, archive age, size and checksum are separate facts. Calculate expiration against the final archive that depends on an object.

Restore verification starts on isolated capacity, reads only the destination and disables outbound work and publication. Compare the content the backup format guarantees, including native catalog, role and extension state, object versions and source position. Report skipped, failed and successful restores separately. Schedule them under the recovery policy and alert when its evidence expires. Report an unverified restore when the destination or machine cannot hold a trial copy.

Operator restores plan a new target and recovered position before replacing a live service. Preserve former data through its retention period. Stop writers, reconcile replays and publish the recovered target after observing its result. Report recovered time and position per store. List later commits in independent stores and external effects such as mail, payments and queued work for reconciliation.

## [04]-[CUTOVER]

| [INDEX] | [STEP]  | [EFFECT]                                                |
| :-----: | :------ | :------------------------------------------------------ |
|  [01]   | Prepare | Create target with compatible API, schema and access    |
|  [02]   | Copy    | Capture a consistent position and follow later writes   |
|  [03]   | Fence   | Pause source writers and obtain the final position      |
|  [04]   | Compare | Bring target to that position and reconcile differences |
|  [05]   | Switch  | Change bindings and allow writes at the target          |
|  [06]   | Retain  | Keep source recoverable until its declared retirement   |

Plans state transfer size, catch-up evidence, target headroom, transfer charge, expected write pause and coverage gaps. Lossless moves preserve all data and metadata required by their contract. Keep the original usable until a supported move is ready. Resume interrupted moves from observed positions and fence receipts. If comparison fails before target writes begin, lift the source fence. After target writes begin, reversal requires a reverse transfer or restore.

## [05]-[POSTGRESQL_TRANSFER]

| [INDEX] | [PAIR]                              | [METHOD]                               |
| :-----: | :---------------------------------- | :------------------------------------- |
|  [01]   | Compatible physical targets         | Base copy and WAL follow               |
|  [02]   | Different suppliers or versions     | Logical publication and subscription   |
|  [03]   | Objects outside logical replication | Separate copy under the final fence    |
|  [04]   | Target without logical access       | Consistent dump and restore with pause |

Logical moves coordinate schema, roles, extensions, collations, large objects, unlogged tables, replica identity, sequences and job state. Refresh published sequences at cutover where supported. Otherwise transfer their exact final values under the write fence. Compatible SQL alone cannot prove that both providers support the required replication mode. Apply final schema and privilege changes before enabling the target. [PostgreSQL logical replication restrictions](https://www.postgresql.org/docs/19/logical-replication-restrictions.html)
