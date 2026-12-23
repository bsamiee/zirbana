# [POSTGRESQL]

Relational databases: servers, roles, pooling, extensions, schema, replication and major upgrades. Use [backup and movement](backup-and-movement.md) for archives, restores and moves.

## [01]-[REQUEST]

```ts
const db = postgres({
    schema: './sql',
    extensions: ['pg_trgm', { name: 'vector', version: '1.0.0' }],
    settings: { statement_timeout: '3s', idle_in_transaction_session_timeout: '30s' },
});

environment('production', {
    services: { postgres: selfHosted.postgres({ on: [db1, db2, db3], memory: '16GiB' }) },
});
```

Apps read `DB_URL` for sessions, `DB_POOL_URL` for transactions and `DB_READ_URL` for reads that can lag. `settings` are database defaults, and service values take `major`, `memory` and server-wide `settings`. Servers end a session idle in a transaction after one minute, unless either states `idle_in_transaction_session_timeout`.

`limits.reservedConnections` keeps direct connections beyond one for each replica, one unless stated. `limits.tempFilePercent` is the percent of the free disk the database's sessions may fill with temporary files. Without it the sessions of every database share half of the free disk.

## [02]-[SUPPLIERS]

| [INDEX] | [VALUE]                   | [CREATES]                              | [POOLED_ENDPOINT]                   | [STANDBY]                    |
| :-----: | :------------------------ | :------------------------------------- | :---------------------------------- | :--------------------------- |
|  [01]   | `selfHosted.postgres()`   | Server and PgBouncer, or a StatefulSet | PgBouncer beside the server, 6432   | One per further machine      |
|  [02]   | `aws.rds()`               | `CreateDBInstance`                     | PgBouncer, or RDS Proxy             | `MultiAZ`                    |
|  [03]   | `google.cloudSql()`       | `instances.insert`                     | PgBouncer, or its pooling           | `availabilityType: REGIONAL` |
|  [04]   | `azure.flexibleServer()`  | `Microsoft.DBforPostgreSQL` server     | Built in on 6432, none on Burstable | `highAvailability.mode`      |
|  [05]   | `digitalocean.postgres()` | `POST /v2/databases`                   | Its connection pools                | `num_nodes` above 1          |
|  [06]   | `neon.postgres()`         | Project                                | Its `-pooler` host                  | Storage spans zones          |
|  [07]   | `supabase.postgres()`     | Project                                | Supavisor                           | Read replicas                |

- PgBouncer for RDS and Cloud SQL runs on each machine. Environments without machines use RDS Proxy, or Cloud SQL's own pooling on Enterprise Plus
- New databases take the newest major the supplier's API lists for production. `major` states another, and an unserved one is refused
- Hosted servers take the plan self-hosted ones take. Roles and the supplier's pools divide the connections the server leaves, and a removed database keeps its data while its logins and pool end
- Roles, grants, extensions and schema are SQL on every supplier. Server settings are `ALTER SYSTEM`, a parameter group, flags or server parameters

## [03]-[SERVER]

Self-hosted servers run one image with PostgreSQL, PgBouncer, pgBackRest and every catalog extension, data at `/var/lib/postgresql`:
- Readiness queries the Unix socket and fails while `listen_addresses` is empty, the state of the image's first-start server
- `max_connections` is `LEAST(<memory> / 9531392, 5000)`, the formula Amazon RDS documents, equal on every copy
- `shared_preload_libraries` starts with `pg_stat_statements` and `auto_explain` and adds what requested extensions need
- Settings of context `postmaster` restart the server inside the `maintenance` hours, others reload
- Volumes are bound to the server's system identifier, and an empty or foreign volume stops the apply

## [04]-[ROLES]

| [INDEX] | [ROLE]    | [HOLDS]                                                             | [EXISTS]         |
| :-----: | :-------- | :------------------------------------------------------------------ | :--------------- |
|  [01]   | `<db>`    | Reads and writes data. Owns the database where no `schema` is given | Always           |
|  [02]   | `_owner`  | Owns the schema and applies it                                      | With `schema`    |
|  [03]   | `_reader` | `SELECT`, with `default_transaction_read_only`                      | Always           |
|  [04]   | `_relay`  | Moves outbox rows                                                   | With queues used |

- `CONNECT` and `TEMPORARY` are revoked from `PUBLIC`, and default privileges run inside the new database
- Connection limits divide `max_connections`, less reserved slots and engine sessions, by the replicas that reach each database
- Fewer connections than replicas refuse the plan, which names the memory needed
- Removed requests set their roles `NOLOGIN` and end their sessions. Database, volume and backups stay

PgBouncer runs `pool_mode = transaction` with `auth_query` against one database and a fallback `*` entry that routes new databases. Limits sit in an included file with no section header, applied by `RELOAD`.

## [05]-[EXTENSIONS]

- Available names and versions come from the target's `pg_available_extension_versions`, or the provider's list before the server exists
- Azure lists allowed names in `azure.extensions`, and preloads are a flag or parameter that restarts the server
- Extensions the supplier lacks refuse the plan by name
- `pg_cron` and `pg_net` run in one database per server, and a second request for either is refused with both owners
- `ALTER EXTENSION UPDATE` is followed by the reindex or restart its release requires. Extensions absent from the request stay

## [06]-[SCHEMA]

```ts
const db = postgres({
    schema: {
        folder: './sql',
        aliases: { 'public.account.full_name': 'public.account.name' },
        backfill: { 'public.account.email_key': 'lower(email)' },
        allow: { 'public.account.fax': 'drop-column' },
        lockTimeout: '3s',
    },
});
```

Files state every wanted object. Plans load them into a scratch database of the same major and extensions and compare its catalog with the live one. Scratch databases run in a temporary container, or on the instance itself at a hosted supplier.

| [INDEX] | [HAZARD]                      | [PLAN]                                                                 |
| :-----: | :---------------------------- | :--------------------------------------------------------------------- |
|  [01]   | Data loss                     | Refused unless `allow` names the object                                |
|  [02]   | Blocking lock                 | Lock level, table size, wait limit                                     |
|  [03]   | Table rewrite                 | Free disk needed, length of the exclusive lock, `maintenance` hours    |
|  [04]   | Index build                   | `CREATE INDEX CONCURRENTLY`, no time limit                             |
|  [05]   | Constraint over existing rows | `NOT VALID`, then `VALIDATE` in its own transaction                    |
|  [06]   | Rename                        | `ALTER … RENAME` between releases, with its pause, named by `aliases`  |
|  [07]   | Filled column                 | Nullable column, keyed batches, then `SET NOT NULL` in a later release |

- Statements that lock take `lockTimeout`, release their place in the lock queue when it passes, and retry with backoff
- Additions run before a release starts, and removals run once no session of the previous release remains
- Plans run first against a scratch copy of the live schema, and a remaining difference refuses them
- Live catalogs are read again under an advisory lock before the first statement, and a changed one needs a new plan
- Interrupted applies continue from the catalog, and invalid indexes are dropped first
- Projects that keep Prisma, Alembic, Drizzle or EF Core omit `schema` and run that tool as a task `on: 'release'`

## [07]-[REPLICATION]

Self-hosted standbys stream through one physical slot each, on separate machines and locations before shared ones:
- `synchronous_standby_names = 'ANY 1 (…)'` holds each commit on the primary and one standby
- Machine agents hold the primary's lease of 15 seconds in the state store, or a Kubernetes `Lease` on a cluster
- Primaries that fail to renew for half a lease stop their server, unless every standby still answers them
- Standbys promote after a full lease, highest received position first, and only with answers from a set that must hold every commit
- Former primaries return through `pg_rewind`, else a new base copy
- Standbys absent past a lease leave the synchronous list, and `max_slot_wal_keep_size` bounds the WAL kept for them
- Hosted suppliers run their own failover behind an endpoint that stays the same
- `DB_READ_URL` reaches the least-lagged ready standby in the caller's location, else the primary
- Reads that follow a write pass its position to `WAIT FOR LSN` before their transaction

`changes(db)` decodes `pgoutput` from a slot with `failover = true`, writes a snapshot and then each commit, and stores its position in the same transaction as its entries. Tables without a key take `REPLICA IDENTITY FULL`.

## [08]-[MAINTENANCE]

Bloated tables take `REPACK (CONCURRENTLY)` in `maintenance` hours. It needs a key and free disk for a second copy of the table and its indexes.

Raising `major` is planned for the `maintenance` hours and refused without a verified restore of a recent backup:
1. `pg_upgrade --check` runs against the live server before the pause
2. PgBouncer pauses, the server stops, and `pg_upgrade --clone` writes new files on XFS or Btrfs, `--copy` elsewhere
3. Full-text, `pg_trgm` and `fuzzystrmatch` indexes are rebuilt, and standbys are copied again
4. Failure at any step starts the old major on its untouched files

RDS, Cloud SQL, Azure and DigitalOcean upgrade in place through their API. Neon and Supabase upgrades, and any upgrade that cannot pause, are moves by logical replication.
