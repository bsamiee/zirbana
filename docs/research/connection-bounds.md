# [CONNECTION_BOUNDS]

Facts on what bounds the connections of each app on a PostgreSQL instance several apps share, on its direct address (`URL`) and its pooled one (`POOL_URL`), read on 2026-11-25 against `BASE` `1552391`: what the server and PgBouncer enforce and how each answers a bound reached, the default pool of each client the app files name, what each hosted PostgreSQL fixes or lets a customer set, how peers place the value, and one form with no number in the engine that a company would set itself. It answers the owner's words on decision [566]'s limit of replicas times four and two more, and repeats nothing of `research/work-model.md` section 05.6 or `research/postgres-19.md`. Sources were read at a release each: PostgreSQL at `REL_19_0`, PgBouncer at `pgbouncer_1_26_1`, each client at its newest release, Pigsty at `v4.6.0`, CloudNativePG at `v1.30.2`, Zitadel at `v4.20.6`, and each vendor's own pages that day. Trials ran on this Mac's Colima guest in one container at a time, `zirbana-trial-research-connections-pg`, from the member's pinned image `ghcr.io/bsamiee/zirbana-postgres@sha256:5dc99781…` (PostgreSQL 19.0-2.pgdg13+1, PgBouncer 1.26.1), PgBouncer started inside it as `postgres` over the ini `crates/catalog/src/relational_database/postgres.rs:78-88` writes, with load from `pgbench` running `SELECT pg_sleep(0.5)`; the container and its anonymous volume were removed after, and no image was pulled. Scripts and outputs sit under `<scratchpad>/agents/research-connections/trial/`.

## [01]-[SERVER]

What PostgreSQL 19.0 enforces, read at `REL_19_0`:

| [INDEX] | [BOUND]                          | [FACT]                                                                                                        | [SOURCE]                                    |
| :-----: | :------------------------------- | :------------------------------------------------------------------------------------------------------------ | :------------------------------------------ |
|  [01]   | `max_connections`                | 100 by default, set at server start alone; shared memory grows with it                                        | `doc/src/sgml/config.sgml:715-740`          |
|  [02]   | `superuser_reserved_connections` | 3 by default, the last slots, superusers alone                                                                | `config.sgml:775-800`                       |
|  [03]   | `reserved_connections`           | 0 by default; slots above the superuser's for roles holding `pg_use_reserved_connections`                     | `config.sgml:744-770`, `postinit.c:958-975` |
|  [04]   | Role `CONNECTION LIMIT`          | Counted at login of a regular backend, never for a superuser, refused `53300` "too many connections for role" | `src/backend/utils/init/miscinit.c:823-829` |
|  [05]   | Database `CONNECTION LIMIT`      | Same check over `datconnlimit`, `53300` "too many connections for database"                                   | `postinit.c:407-414`                        |
|  [06]   | Race                             | Each limit is approximate: two logins at the last slot can both fail                                          | `ref/create_role.sgml:408-411`              |

- Role limits refuse a connection and never queue it: the server holds one process per session and has no wait
- PgBouncer's `auth_query` runs as `postgres`, a superuser, so it counts against no app's role

## [02]-[POOLER]

PgBouncer 1.26.1 of 2026-10-14 is its newest release. Its pools are per database and user pair, and each server connection logs in as the client's user, so an app's pooled and direct connections count against one role:

| [INDEX] | [SETTING]                     | [DEFAULT]    | [MEANING]                                                                   | [SOURCE]                     |
| :-----: | :---------------------------- | :----------- | :-------------------------------------------------------------------------- | :--------------------------- |
|  [01]   | `max_client_conn`             | 100          | Client connections across every pool                                        | `doc/config.md:97-122`       |
|  [02]   | `default_pool_size`           | 20           | Server connections per database and user pair                               | `config.md:124-130`          |
|  [03]   | `max_user_connections`        | 0, unlimited | Server connections per user over every database; also per user in `[users]` | `config.md:194-211`, `:1494` |
|  [04]   | `max_user_client_connections` | 0, unlimited | Client connections per user; also per user in `[users]`                     | `config.md:213-226`, `:1533` |
|  [05]   | `max_db_connections`          | 0, unlimited | Server connections per database; also per database in `[databases]`         | `config.md:160-176`          |
|  [06]   | `server_idle_timeout`         | 600 s        | Idle server connection held this long before it closes                      | `config.md:758-763`          |
|  [07]   | `server_login_retry`          | 15 s         | After a failed login, new clients of an empty pool fail at once             | `config.md:772-788`          |
|  [08]   | `query_wait_timeout`          | 120 s        | Client waiting longer for a server is disconnected                          | `config.md:1087-1096`        |

How PgBouncer answers a role limit reached, in source:
- Failed server logins kill every waiting client of its pool with the server's own error, unless the pool already holds a connected server (`src/server.c:74-92`, `:100-118`, `:190-195`)
- Clients of a pool marked failed proceed where the pool holds a server, else fail with "server login has been failing" (`src/objects.c:879-888`)
- Pools holding a server therefore queue at the role's limit, and an empty pool refuses
- Users named in `[users]` and absent from `auth_file` log in through `auth_query` (`config.md:1459-1475`), and a `RELOAD` takes a changed `[users]` row with no client dropped (trial T2b)
- `check_limits` only logs the file descriptors it needs, `max_client_conn + 10 +` each pool's size, and raises no limit (`src/main.c:809-840`); the image's container starts with `nofile` 1024 soft and 524288 hard

## [03]-[TRIALS]

Each on one instance of `max_connections` 100, runtime roles `app` and `other`:

| [INDEX] | [CASE]                                                                                                                                      | [RESULT]                                                                                      |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------------------ | :-------------------------------------------------------------------------------------------- |
|  [01]   | HEAD's form: limit 6 (one replica), HEAD's ini, 10 pooled clients                                                                           | 0 failed; PgBouncer logged `server login failed: FATAL too many connections for role`         |
|  [02]   | HEAD's form, PgBouncer fresh, 6 direct sessions held, then 10 pooled clients                                                                | Pooled clients refused `too many connections for role "app"`                                  |
|  [03]   | HEAD's form, 10 direct clients, a client's default pool on `URL`                                                                            | Refused `too many connections for role "app"`                                                 |
|  [04]   | HEAD's form, pooled load ended, then 4 direct logins (the worker's pool)                                                                    | PgBouncer held 6 idle servers; each of the 4 refused `too many connections for role`          |
|  [05]   | HEAD's ini, 150 pooled clients                                                                                                              | Refused `no more connections allowed (max_client_conn)`                                       |
|  [06]   | `[users]` caps of 8 per role, limits 12, `max_client_conn` 10000, `nofile` raised; `app` 300 pooled clients and 4 direct, `other` 10 pooled | 0 failed for both; `app` 8 active and 292 waiting, `other` served at its cap, 4 direct passed |
|  [07]   | Cap of `app` lowered to 4 by `RELOAD` under 20 clients                                                                                      | 0 failed; the 8 servers held stay until they close                                            |
|  [08]   | Cap 4, 2000 pooled clients                                                                                                                  | 1920 served, 80 disconnected by `query_wait_timeout`; PgBouncer's RSS grew 13 to 18 MiB       |

- T1f outlasts the load by `server_idle_timeout`: a burst on `POOL_URL` refuses the worker library on `URL` for up to ten minutes
- T2a holds both goals on the pooled address: no app took another's server connections, and no client was refused
- T2c is the pooled address's one refusal: a client waiting past `query_wait_timeout`, which `SHOW POOLS` reads beforehand as `cl_waiting` and `maxwait`

## [04]-[CLIENTS]

Default pool of each client the app files name, at its newest release, and whether it opens connections before use:

| [INDEX] | [CLIENT]               | [RELEASE]          | [MAX]                      | [EAGER]                            | [SOURCE]                                                      |
| :-----: | :--------------------- | :----------------- | :------------------------- | :--------------------------------- | :------------------------------------------------------------ |
|  [01]   | `pg` through `pg-pool` | 3.14.0, 2026-05-18 | 10                         | No                                 | `pg-pool@3.14.0:index.js:89`                                  |
|  [02]   | Postgres.js            | 4.1.1, 2026-11-11  | 10, 3 on Workers           | No, `min: 0`                       | `postgres@4.1.1:src/index.js:488-489`                         |
|  [03]   | `Bun.SQL`              | 1.4.5, 2026-11-19  | 10                         | Not read                           | `oven-sh/bun@bun-v1.4.5:src/js/internal/sql/options.ts:758`   |
|  [04]   | `@effect/sql-pg`       | 4.1.5, 2026-11-20  | 10                         | No, min 0                          | `@effect/sql-pg@4.1.5:dist/PgPool.js:116-120`                 |
|  [05]   | `psycopg_pool`         | 3.3.3, 2026-09-22  | 4, `max_size` = `min_size` | Yes, 4                             | `psycopg_pool/pool.py:49-50`, `base.py:119-120`               |
|  [06]   | `asyncpg.create_pool`  | 0.32.0, 2026-10-06 | 10                         | Yes, `init_size` = `min_size` = 10 | `asyncpg@v0.32.0:asyncpg/pool.py:426-427`, `:1202-1204`       |
|  [07]   | SQLAlchemy `QueuePool` | 2.1.9, 2026-11-16  | 5 and 10 overflow          | No                                 | `rel_2_1_9:lib/sqlalchemy/pool/impl.py:75-76`                 |
|  [08]   | Npgsql                 | 11.0.0             | 100                        | No, `MinPoolSize` 0                | `v11.0.0:src/Npgsql/NpgsqlConnectionStringBuilder.cs:818-840` |
|  [09]   | `sqlx`                 | 0.9.1              | 10                         | No, min 0                          | `sqlx-core-0.9.1/src/pool/options.rs:151-152`                 |
|  [10]   | `deadpool-postgres`    | 0.14.2             | CPUs times 2               | No                                 | `deadpool-0.13.1/src/util.rs:14-16`                           |
|  [11]   | Zitadel, the directory | 4.20.6             | 10 open, 5 idle            | Not read                           | `zitadel@v4.20.6:cmd/defaults.yaml:265-266`                   |

- Every default sits above decision [566]'s 6 for one replica, and the worker library's own 4 (`crates/worker/src/postgres.rs:205`) logs in as the same role
- Listeners take one session of its own: Postgres.js's `listen` opens a pool of `max: 1` (`src/index.js:359-380`)
- Eager pools on `URL` past a role's limit fail at start (T1c), and on `POOL_URL` cost no server connection until it runs a transaction (T2a)

## [05]-[HOSTED]

Each hosted PostgreSQL of `research/work-model.md` section 04.2, from its own pages that day:

| [INDEX] | [VENDOR]       | [MAX_CONNECTIONS]                                | [RESERVED]                               | [POOLER]                                                                     | [MAJOR_19]      |
| :-----: | :------------- | :----------------------------------------------- | :--------------------------------------- | :--------------------------------------------------------------------------- | :-------------- |
|  [01]   | Neon           | `max(100, min(4000, floor(CU × 450.61)))`, fixed | 7 superuser                              | PgBouncer, `default_pool_size` 0.9 × `max_connections`, 10000 clients, fixed | Yes, 2026-11-19 |
|  [02]   | Supabase       | 60 to 500 by compute, CLI sets it                | Not stated                               | Supavisor and PgBouncer, pool size per role in the dashboard                 | No, 17          |
|  [03]   | Amazon RDS     | `LEAST(memory / 9531392, 5000)`, parameter group | `reserved_connections` from 16           | RDS Proxy, extra cost, `MaxConnectionsPercent` 100                           | Preview only    |
|  [04]   | Cloud SQL      | 25 to 1000 by memory, a flag                     | `reserved_connections` flag              | Enterprise Plus alone, `max_pool_size` 50 per pair, 5000 clients             | No, 18          |
|  [05]   | Crunchy Bridge | 500 by default, settable                         | Not stated                               | PgBouncer by `crunchy_pooler`, not on Hobby                                  | No, 18          |
|  [06]   | PlanetScale    | By size, settable                                | Role holds `pg_use_reserved_connections` | PgBouncer, 20 per pair, 100 clients, `max_user_connections` settable         | No, 18          |

Sources: `neon.com/docs/reference/compatibility` and `/docs/connect/connection-pooling` (updated 2026-11-18 and 2026-11-14), `supabase.com/docs/guides/platform/compute-and-disk`, `docs.aws.amazon.com/AmazonRDS/latest/UserGuide/CHAP_Limits.html`, `docs.cloud.google.com/sql/docs/postgres/flags` and `/managed-connection-pooling` (updated 2026-11-24), `docs.crunchybridge.com/concepts/connection-pooling`, `planetscale.com/docs/postgres/connecting/pgbouncer`.

- Neon's 450.61 per CU is 4 GiB over 9531392 bytes, the divisor of RDS's formula, so two vendors size a connection at 9.09 MiB of memory
- Neon fixes its pooler, so a role's `CONNECTION LIMIT` is the one bound of an app there, and Neon's PgBouncer answers it as section 02 states, where its version matches
- `neon_superuser` holds `CREATEROLE` and sets a role's parameters by `ALTER ROLE … SET`, and no Neon page names `CONNECTION LIMIT`
- Of this table's vendors Neon alone offers 19, and RDS in preview, so every other vendor is refused under the held major

## [06]-[PEERS]

| [INDEX] | [PEER]        | [VALUE]                                                                                                                                                                           | [PLACED]                         | [SOURCE]                                                                                               |
| :-----: | :------------ | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------- | :----------------------------------------------------------------------------------------------------- |
|  [01]   | CloudNativePG | `connectionLimit` per managed role and per `Database`, -1 by default                                                                                                              | Cluster and its databases        | `api/v1/cluster_types.go:2696-2700`, `database_types.go:164-168`                                       |
|  [02]   | Pigsty        | `connlimit` and `pool_connlimit` per user, `pool_size` and `pool_connlimit` per database; `max_connections` 500 behind PgBouncer, `max_client_conn` 20000, `default_pool_size` 50 | Cluster's user and database rows | `roles/pgsql/templates/oltp.yml:14`, `pgbouncer.ini:48-55`, `pgbouncer.useropts`, `pgbouncer.database` |
|  [03]   | Neon          | Pool per user and database at 0.9 of the server, no per-role value                                                                                                                | None                             | Section 05 row [01]                                                                                    |
|  [04]   | Supabase      | One pool size per role                                                                                                                                                            | Project                          | Section 05 row [02]                                                                                    |

Each peer states a count per role or per database, unlimited by default, and leaves the split of one server among its roles to its user.

## [07]-[RECOMMENDATION]

One form, every value derived from what the definition and the server hold:
- Capacity of an instance is its `max_connections` less `superuser_reserved_connections` and `reserved_connections`, read by `SHOW` at apply on every form
- Machine form sets `max_connections` at container start to `LEAST(memory / 9531392, 5000)`, the formula RDS and Neon publish, with decision [453]'s memory settings; a development part and a fixture keep 19.0's 100
- Engine's own roles (the mover's in each database, the migrator during apply) take their limits off the capacity first
- Each runtime role takes `CONNECTION LIMIT` of its share of the rest, in proportion to the replicas of the processes that reach its request (`Wanted::replicas` holds them), unless its request states another count, which the share takes first
- PgBouncer writes one `[users]` row per runtime role: `max_user_connections` of its share less one session per replica, kept for a listener or a session lock on `URL`, and `max_user_client_connections` of its share of `max_client_conn`
- `max_client_conn` is the pooler's `nofile` less 10 and every cap, with the container's soft `nofile` raised to its hard limit
- Apply writes the ini and runs `RELOAD`, and the plan refuses by name a stated count past the capacity or a share under its replicas and one
- Worker library opens decision [306]'s pool on `POOL_URL`, since the work schema takes transaction locks alone (`crates/worker/src/postgres.rs:75`, `postgres.sql:331`, `:352`), so app code alone reaches `URL`
- `cl_waiting` and `maxwait` of `SHOW POOLS` per role are metrics of the instance's telemetry with an alert before `query_wait_timeout` disconnects a client

Companies state another value as `postgres({ connections })`, a count of its role's server connections, per database as the owner asked and as CloudNativePG and Pigsty place it; this changes what a consumer writes, so it is the owner's choice.

Caveats:
- Apps filling their own default pool on `URL` are refused past their share, since the server queues nothing; the bound holds on `POOL_URL` alone, which app files and `SHAPE.md` section 05.1 already name for queries
- At Neon the pooler takes no cap, so the share is the role's `CONNECTION LIMIT` alone, and an app's own direct sessions can starve its pooled ones there (T1b)
- Stated counts hold in every environment, so one refuses an environment whose instance is smaller than the counts stated on it
- Lowered caps take effect as held server connections close (T2b)
- Worker library on `POOL_URL` is unverified through a full lease cycle

Alternatives and what each loses:

| [INDEX] | [FORM]                                                                 | [LOSES]                                                                      |
| :-----: | :--------------------------------------------------------------------- | :--------------------------------------------------------------------------- |
|  [01]   | HEAD's replicas times four and two more                                | Clients at their defaults (T1b, T1c, T1f), and its own client goes uncounted |
|  [02]   | Limits from demand, `max_connections` above their sum (decision [566]) | Memory bound, Neon's fixed `max_connections`, and clients' unknown defaults  |
|  [03]   | Pooler caps alone, no role limit (peers' -1)                           | Direct address's bound, and every bound at Neon                              |
|  [04]   | Equal shares per role                                                  | Proportion: a ten-replica API and a one-replica job take the same            |
|  [05]   | `connections` of an instance as `max_connections`                      | Neon, where it is fixed, and any per-database value                          |
|  [06]   | `reserved_connections` for the engine's roles                          | Neon, where instance settings are fixed                                      |
|  [07]   | Session-mode pooler in front of `URL`                                  | Eager pools (asyncpg's 10), which wait to `query_wait_timeout`               |

## [08]-[CONTRADICTIONS]

| [INDEX] | [LINE]                                                     | [FACT]                                                                                                                                   |
| :-----: | :--------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `docs/DESIGN.md:1792` decision [566]                       | Replicas times four and two more refuse every client default (T1b, T1c, T1f), and a sum above `max_connections` overruns memory and Neon |
|  [02]   | `docs/DESIGN.md:369`, `:426`                               | Queues need no session feature: the work schema takes transaction locks alone                                                            |
|  [03]   | `docs/research/work-model.md:127`, `:145`, `:330`          | `max_connections` is the capacity shares split, never a sum above the limits                                                             |
|  [04]   | `docs/research/shape-whole.md:265`                         | Role bounds derive from the server's capacity, and a request can state a count                                                           |
|  [05]   | `crates/planner/src/share.rs:129`                          | Its limit closure is the form of row [01]                                                                                                |
|  [06]   | `crates/catalog/src/relational_database/postgres.rs:78-88` | `max_client_conn` 100 is one limit every app on the instance shares (T1e)                                                                |

## [09]-[UNVERIFIED]

- Worker library's lease, renew, and complete through PgBouncer in transaction mode, settled by `live-tests/tests/postgres_store_keeps_its_work.rs` pointed at `POOL_URL`
- `CREATE ROLE … CONNECTION LIMIT` and `ALTER ROLE … IN DATABASE … SET temp_file_limit` by `neon_superuser`, settled by both statements on a free Neon project
- Neon's PgBouncer version and its answer at a role's limit, settled by 10 pooled clients over a role of limit 6 on that project
- `Bun.SQL` and Zitadel opening connections before use, settled by `pg_stat_activity` after each starts idle
