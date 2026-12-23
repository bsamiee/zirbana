# [BACKUP_AND_MOVEMENT]

Copies of stored data, recovery to a time, and moves between machines, versions and suppliers.

## [01]-[REQUEST]

```ts
environment('production', {
    services: { postgres: selfHosted.postgres({ on: [db1, db2] }) },
    backup: { every: '6h', keep: '30d', to: backblaze.b2({ bucket: 'studio-backup' }) },
    maintenance: { days: ['sun'], start: '02:00', end: '05:00', zone: 'Europe/Berlin' },
});
```

- Every environment with stored data has backups. Omitted fields give `every: '1d'` and `keep: '7d'`
- Omitted `to` uses self-hosted object storage on a machine that holds none of the sources, and plans name a failure domain they share
- Local sessions and previews keep no backup
- `to` takes any supplier of `bucket` and is independent of the ones used for uploads and state
- Service values take `backup` to differ from their environment

## [02]-[COPIES]

| [INDEX] | [STORE]                | [METHOD]                                                           | [RECOVERS_TO]               |
| :-----: | :--------------------- | :----------------------------------------------------------------- | :-------------------------- |
|  [01]   | Self-hosted PostgreSQL | Archived WAL, weekly full, incremental each `every`, by pgBackRest | Any archived commit         |
|  [02]   | Hosted PostgreSQL      | Supplier's own archive, and `pg_dump -Fc` each `every`             | Supplier's window, dumps    |
|  [03]   | Key-value store        | `valkey-cli --rdb`, or the supplier's snapshot export              | Each copy                   |
|  [04]   | ClickHouse             | `BACKUP DATABASE` with `base_backup`, weekly full                  | Each copy                   |
|  [05]   | Bucket                 | Changed objects, then a dated listing of every key                 | Each listing                |
|  [06]   | Volume of a container  | Freeze, reflink clone, thaw, upload                                | Each copy, as after a crash |
|  [07]   | Cache, search index    | None                                                               | Rebuilt                     |

Timers on the machine holding the data run copies and write straight to the destination, with the computer that applied switched off. Controllers run them for hosted suppliers.

- `apply` writes the timer and the destination's key, in a file `root` alone reads. Without a stated key a machine uses its cloud identity
- Copies have until the next one is due. An interrupted copy is discarded by the next, and changes to the environment never wait for one
- Timers leave with their policy, their last database or `destroy --workloads`

### [02.1]-[POSTGRESQL_ARCHIVE]

- `archive_command` pushes each segment, and `archive_timeout` closes one at least each 60 seconds
- `archive-push-queue-max` equals the volume's spare room. Past it pgBackRest drops WAL, recovery to a time stops at the gap, and a full backup starts
- `repo1-block` and `repo1-bundle` are on, and `repo1-cipher-type=aes-256-cbc` takes a passphrase kept in state
- `verify` runs after each backup, and `expire` runs only after it passes
- Standbys take the copy where one streams

Recovery windows of hosted suppliers, read from their API at plan:

| [INDEX] | [SUPPLIER]            | [WINDOW]                                         | [RESTORES_INTO]           |
| :-----: | :-------------------- | :----------------------------------------------- | :------------------------ |
|  [01]   | RDS                   | 0 to 35 days, 1 when the API request states none | New instance              |
|  [02]   | Cloud SQL             | 7 days, 35 on Enterprise Plus                    | New instance              |
|  [03]   | Azure Flexible Server | 7 to 35 days                                     | New server                |
|  [04]   | DigitalOcean          | 7 days                                           | New cluster               |
|  [05]   | Neon                  | 6 hours Free, 7 days Launch, 30 days Scale       | Branch                    |
|  [06]   | Supabase              | By add-on, daily copies otherwise                | Same project, new project |

`keep` sets the supplier's window up to its limit, and dumps in the destination cover the rest.

### [02.2]-[PROTECTION]

Production credentials can add copies and destroy none:
- S3 and B2 use versioning with governance-mode Object Lock, Cloud Storage a retention policy, Azure version-level immutability
- R2 takes a lock rule for each finished prefix, since a rule over the bucket refuses pgBackRest's rewrite of `backup.info`
- Locks last `keep` and one full-backup interval, since an incremental needs its base
- Destinations without a lock are named in the plan with what a stolen key could delete

## [03]-[VERIFIED_RESTORES]

Controllers restore the newest copy of each store daily, from the destination alone, on a machine that holds no source:

| [INDEX] | [STORE]    | [COMPARES]                                                                    |
| :-----: | :--------- | :---------------------------------------------------------------------------- |
|  [01]   | PostgreSQL | Row counts, extensions, roles and settings, and `pg_amcheck --heapallindexed` |
|  [02]   | Key-value  | `DBSIZE` against the snapshot                                                 |
|  [03]   | ClickHouse | `CHECK TABLE` for each table                                                  |
|  [04]   | Bucket     | Size and `ETag` of a sample and the full key list                             |

Restored servers run `--archive-mode=off` and never write to the repository they read. Copies overdue by more than their longest measured run, or a day without a verified restore, raise a page. Environments with one machine run the comparison there at low priority, and a store larger than free disk is named unverified.

## [04]-[RESTORES]

`zirbana restore production orders --to 2027-03-01T09:15:00Z` plans first and lists what the past cannot hold: jobs other databases completed, charges and mail sent, users added since.

1. Create a new server or database beside the live one and recover it to the time
2. Compare its schema with the definition
3. Stop writers and swap names, the live database becoming `orders_before_<time>`. Hosted instances swap endpoints
4. Start writers, and let queues repeat sends the recovered database lacks
5. Keep the former database until an operator deletes it

One database of a shared server is recovered through a side server and `pg_dump`. Buckets are recovered into a new bucket. Restoring an environment restores each store to its nearest point at or before the time, and prints every point, since separate stores share no instant.

## [05]-[MOVES]

Changed suppliers, regions, machines or majors produce a move with no further declaration:

| [INDEX] | [STEP]  | [ENGINE]                                                         | [WRITES]  | [REVERSAL]                  |
| :-----: | :------ | :--------------------------------------------------------------- | :-------- | :-------------------------- |
|  [01]   | Prepare | Creates the target, its roles, extensions and schema             | Continue  | Delete target               |
|  [02]   | Copy    | Transfers data, then follows changes until lag is seconds        | Continue  | Delete target               |
|  [03]   | Fence   | Revokes writes at the source and ends sessions, in `maintenance` | Stopped   | Lift fence                  |
|  [04]   | Compare | Drains the last changes and compares both sides                  | Stopped   | Lift fence, source is whole |
|  [05]   | Switch  | Replaces variables, restarts processes, opens the target         | At target | Reverse move                |
|  [06]   | Retain  | Keeps the source closed and backed up                            | At target | Operator deletes the source |

Plans print method, bytes, predicted pause and step 4 as the last point of free return. PostgreSQL methods follow the pair:

| [INDEX] | [PAIR]                                    | [METHOD]                                                             |
| :-----: | :---------------------------------------- | :------------------------------------------------------------------- |
|  [01]   | Self-hosted servers of one major          | Standby on the target, promoted at the switch                        |
|  [02]   | Different suppliers or majors             | Publication for all tables, subscription at the target               |
|  [03]   | Large objects, unlogged or keyless tables | `pg_dump` and `pg_restore` inside the fence, with the pause it takes |

- Sequences copy by `REFRESH SEQUENCES` where both servers run 19 or later, else by `last_value` and `is_called` with `setval`
- Schema changes to the source wait until the move ends
- Failed comparisons lift the fence and name each difference
- Interrupted moves continue at the first step without an outcome
- Moves whose every method loses something are refused with what would be lost
- Targets missing an extension, a setting or a major refuse the plan before anything is created
