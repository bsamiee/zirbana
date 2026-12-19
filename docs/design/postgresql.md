# PostgreSQL 19

A database request creates a database and the roles its application needs. The server owns startup configuration and storage. The database owns its defaults, installed extensions, grants, work records and declared SQL objects. PgBouncer supplies the transaction pool.

## What to declare

```ts
const db = postgres({
    structure: './sql',
    settings: { statement_timeout: '3s', jit: false },
    extensions: ['pg_trgm', 'pg_stat_statements', { name: 'vector', version: '1.0.0' }],
});
```

Server settings belong to the local or named environment's PostgreSQL configuration. Numeric, boolean and textual values retain their native meaning. A setting that changes the server's listener, storage path, configuration ownership or internal revision conflicts with the service. Use PostgreSQL's name, context and value rules. Scope matters even when two parameters have the same spelling.

## Four independent observations

| Question | Evidence | Consequence |
| --- | --- | --- |
| Is the cluster the one that was deployed? | Named volume creation time and the server's system identifier | Stop on loss or substitution. Starting an empty server would conceal data loss. |
| What configuration did the server accept? | Active settings, configuration files, restart requirements and loaded revision | Reload an eligible change. Replace the server group when startup settings require it. Report conflicting overrides. |
| Which extension operations can succeed? | Installed versions, available control files, prerequisites, upgrade paths and effective search locations | Resolve installations and upgrades per database. An already satisfied pin needs no update. |
| Can a client actually use the database? | Ownership, login, role limits, grants, database defaults, pooler settings and active server connections | Repair only the differences. A change in database defaults must reach fresh pool sessions. |

An invalid reload must preserve the previous working configuration. An interrupted first boot can leave initialized storage without a usable listener. Reuse that volume and restore the startup files on the next attempt. Do not run initialization again over existing data.

## The extension catalog

The standard image exposes 90 SQL extensions. The spatial image exposes the same set and nine more. The count describes the published images for this release. The running PostgreSQL catalogs are authoritative for any individual target.

| Request | Resolution |
| --- | --- |
| Transactions, statistics, graph, vector search or text search | Use the standard image. Install the requested extensions and their necessary dependencies. |
| PostGIS, PostGIS raster, SFCGAL, topology, point clouds, routing, H3 or H3 with PostGIS | Select the spatial image for the server. A retained spatial volume keeps its libraries. |
| An extension requiring startup code | Combine its preload with the declared libraries. Preserve prior requirements of retained data. |
| `pg_cron` or `pg_net` | Bind its worker to one owning database on that server. Report conflicting owners together. |
| Logical decoding plug-ins | Keep output libraries and their native PostgreSQL settings distinct from SQL installation. |

An available control file does not mean the extension is enabled. Installation does not mean a worker is running, a decoding slot exists or the client role can use an operation. New databases can inherit extensions from `template1`. When the target catalog cannot yet be read, defer the decision until creation. Resolve independent installations before dependent upgrades. Never drop an extension merely because a request disappeared.

## Connections and roles

Use the direct endpoint for session state, schema work, listeners and session locks. Use the pooled endpoint for short transactions. A read endpoint may still lead to the primary. It carries no promise of a synchronized replica.

Budget from the observed server connection limit, reserved slots, administrative work, readers, migration and worker roles, replica demand and PgBouncer's file descriptor limit. Direct and pooled server sessions count against a role together. A sender can need several client connections for each replica even when its server pool stays small. At a constrained descriptor limit, distribute waiting capacity by demand. The descriptor ceiling does not predict useful throughput.

Compare the pooler's included limits file with `SHOW CONFIG` and `SHOW USERS`. PgBouncer can retain a user in memory after its entry disappears from the file. Compare the limits of every declared role. Verify retirement through login state and session draining. In a named plan, `poolerLoaded` reports whether the running limits agree with the file. A missing observation leaves the field absent. Apply computes the desired limits from current capacity, reloads changed or inactive settings and reads them back. Changing defaults on an existing database also requires old pooled backends to drain. Removing access can require disabling login, draining clients and then retiring the role.

## Declarative structure

The SQL directory describes the end state. Apply the declaration under its intended owner in an isolated shadow database with matching extension and configuration context. Compare native namespaces, dependencies and supported objects. Use the schema planner's operations against the live database. Keep a digest of completed work. An unchanged digest cannot establish that nobody altered a live object.

Order changes across schemas by dependencies, including indirect view dependencies. Refuse a removal that would silently cascade into a retained object. Exclude extension-owned members from ordinary application DDL. Treat unmodeled objects, data-changing statements and server-wide commands as outside the declarative contract. An error in a later group can follow committed SQL. Re-observe before retrying.

## Further work

1. Surface locks, rewrites, data checks, disk demand, expected worker load and blocked dependents for each native plan. Cover global statements, role dependencies and multi-schema changes whose creation and removal orders conflict. Preserve statement outcomes through partial failure.
2. Support controlled maintenance using native concurrent index operations, `REPACK`, vacuum progress and statistics. Show the duration and owner of blocking work. Avoid choosing an action solely from a table's size.
3. Replicate with explicit lag, slot and timeline ownership. Carry a write position to a read that needs it. During a logical move, fence the old writer, synchronize sequences and prove that the destination reached the chosen position before switching traffic.
4. Restore a physical base backup and archived WAL to a chosen instant on an isolated volume. Compare cluster identity, extension availability, roles, data and application behavior before promotion. Keep the source until the recovery window closes.
5. Resolve major upgrades and managed PostgreSQL moves against both catalogs. Include native libraries, target restrictions, upgrade paths, index rebuilds, fallbacks, downtime and the last reversible point. A provider's advertised PostgreSQL version alone cannot authorize a move.
