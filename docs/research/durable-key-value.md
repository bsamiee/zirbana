# [DURABLE_KEY_VALUE]

Facts behind the open request of `DESIGN.md:359` at `HEAD`, key-value data that is kept and never evicted beside `cache()`: who keeps such data in backends of one machine to a few and whether a PostgreSQL table serves it, which backends of this product hold no database, what peers offer and what a consumer writes for each, what one Valkey 9.2.0 instance can hold at once, and what each form of the request costs. Sources were read on 2026-11-24: Rails at `v8.1.4.1`, Solid Cache `v1.0.10`, Solid Queue `v1.7.2`, Solid Cable `v4.1.0`, the `laravel/laravel` skeleton `v13.11.0` and `laravel/framework` `v13.44.1`, Django `6.1.3`, Encore `v1.58.10`, SST `v4.17.2`, Coolify `v4.7.6`, `dokku/dokku-redis` `2.7.0`, `@upstash/ratelimit` `v2.2.2`, Valkey at tag `9.2.0` (still the newest, with 9.1.4 and 9.0.8 beside it), and vendor documentation pages on that day. Every trial ran on this Mac's Docker 29.5.2 (Colima, Ubuntu 24.04 guest, 4 CPUs) against the catalog's pin `valkey/valkey:9.2.0@sha256:1c2b25b0…` and `postgres:19-trixie` (19.0-2.pgdg13+1). `V:` is `valkey-io/valkey@9.2.0:`. This file repeats nothing `research/parts.md` sections 03 and 05.4 or `research/queue-store.md` record, and it decides nothing: no row picks a form or closes a gap.

## [01]-[USES]

Data a backend of this size keeps in a key-value store, what losing it on eviction or restart does, and how a PostgreSQL table holds it:

| [INDEX] | [USE]             | [LOSS_DOES]                                          | [TTL]  | [POSTGRESQL_FORM]                                                    | [SOURCE]                                   |
| :-----: | :---------------- | :--------------------------------------------------- | :----- | :------------------------------------------------------------------- | :----------------------------------------- |
|  [01]   | Sessions          | Logs users out                                       | Yes    | Django's default `db` engine; Laravel's default `database` driver    | Django `sessions.txt:88-98`; section 02    |
|  [02]   | Rate-limit counts | Resets a window, so a client passes its limit once   | Yes    | Upsert counter, `INSERT … ON CONFLICT DO UPDATE … RETURNING`         | Rails `rate_limiting.rb:31-35`; trial [05] |
|  [03]   | Feature flags     | Loses the source of truth where no other copy exists | No     | Plain table                                                          | Cloudflare storage options page            |
|  [04]   | Idempotency keys  | Repeats a side effect a key existed to stop          | Yes    | Unique index, `ON CONFLICT … DO SELECT` of 19                        | `research/queue-store.md` section 03       |
|  [05]   | Job state         | Loses work                                           | Varies | This product's queue is pgmq on PostgreSQL already                   | `DESIGN.md` section 06.5                   |
|  [06]   | Leaderboards      | Loses ranks unless rebuilt from rows held elsewhere  | No     | Indexed column and `ORDER BY`; Valkey's sorted set is the native fit | Not read further                           |
|  [07]   | Presence          | Shows a user offline until the next heartbeat        | Yes    | Not needed: rebuilt by heartbeats                                    | Not read further                           |
|  [08]   | Locks             | Lets two holders in at once                          | Yes    | Advisory lock, which ends with its session or transaction            | `research/postgres-19.md` section 02 [05]  |

- Six of the eight carry a TTL by their nature, so a store that evicts only keys with a TTL still evicts them (section 05 [06], trial [03])
- PostgreSQL 19 has no time-based removal of rows (`research/postgres-19.md` section 02 [13]) and pg_cron enters no image (decision [319]), so expiry in a table is a `DELETE` the app or a worker schedule runs
- An unlogged table is truncated after a crash, so it holds counters and presence and nothing in rows [01], [03], [04], [08]
- Django's documentation states the effect of row [01] in words: eviction "can occur if the cache fills up or the cache server is restarted, and it will mean session data is lost, including logging out users", and "unless your cache is definitely configured for sufficient persistence, opt for the cached database backend" (`django/django@6.1.3:docs/topics/http/sessions.txt:88-98`)
- Sidekiq's wiki, edited 2026-02-11, asks for "two separate Redis instances, each configured appropriately" for a cache and for kept job data, and refuses namespaces for the split (`github.com/sidekiq/sidekiq/wiki/Using-Redis`, section "Multiple Redis instances")

## [02]-[FRAMEWORKS]

What three web frameworks default to for kept key-value data, and what moving it off Redis gave up:

| [INDEX] | [FRAMEWORK]   | [SESSIONS]               | [CACHE_DEFAULT]           | [QUEUE_DEFAULT]     | [SOURCE]                                                |
| :-----: | :------------ | :----------------------- | :------------------------ | :------------------ | :------------------------------------------------------ |
|  [01]   | Rails 8.1.4.1 | Cookie store, 4096 bytes | Solid Cache, a table      | Solid Queue, tables | `cookie_store.rb:13-18`; `app_base.rb:118-119, 750-754` |
|  [02]   | Laravel 13    | `database`               | `database`                | `database`          | `laravel/laravel@v13.11.0:.env.example:30, 38, 40`      |
|  [03]   | Django 6.1.3  | `backends.db`            | `LocMemCache`, in process | None                | `django/conf/global_settings.py:510, 522-524`           |

Rails:
- `rails new` runs `solid_cache:install solid_queue:install` and `solid_cable:install` unless `--skip-solid` (`railties/lib/rails/generators/app_base.rb:118-119, 750-754`), and the generated Kamal file holds a Redis accessory only under `--skip-solid` (`app_generator.rb:280`)
- The Rails 8 announcement states the reason: "Disks have gotten fast enough that we don't need RAM for as many tasks", and the three adapters drop Redis as an "accessory service dependency" (`rubyonrails.org/2024/11/7/rails-8-no-paas-required`)
- `rate_limit` keeps its counts in `config.action_controller.cache_store`, which defaults to `config.cache_store`, so a new app counts in Solid Cache's table (`actionpack/lib/action_controller/metal/rate_limiting.rb:31-35, 66`)
- Solid Cache evicts first in, first out: expiry takes the lowest ids (`rails/solid_cache@v1.0.10:app/models/solid_cache/entry/expiration.rb:37`), every entry ages out at `max_age`, two weeks by default (`README.md:146`), and no entry is exempt
- 37signals measured Solid Cache on Basecamp against its Redis cache: reads 40% slower, a cache 6 times larger on storage 80% cheaper, and p95 request time from 375 ms to 225 ms (`dev.37signals.com/solid-cache`, 2023-10-03)
- Solid Cable polls a table and keeps messages a day by default (`rails/solid_cable@v4.1.0:README.md:3, 84`); Solid Queue claims rows with `FOR UPDATE SKIP LOCKED` (`rails/solid_queue@v1.7.2:README.md:7`)

Laravel:
- `Illuminate\Cache\DatabaseStore` serves `increment`, `forever`, and `lock` from tables (`laravel/framework@v13.44.1:src/Illuminate/Cache/DatabaseStore.php:244, 329, 342`), so counters, kept keys, and locks need no Redis
- Its Redis configuration puts the `default` connection on database 0 and `cache` on database 1 of one server (`config/database.php:162, 175`), and both share that server's one eviction policy (section 05 [01])

## [03]-[SHAPES]

What a backend of this product may hold, read from the specs at `HEAD`:
- `needs` of an app is any set of requests, and none is required (`SHAPE.md` section 03.3); `files(folder)` and `image(reference)` apps need no part
- Instances are derived per category and member in an environment (decision [109]): a `cache()` alone derives `valkey-cache`, a `stream()` derives `valkey-stream`, and a `queue()` or `schedule(…, { into })` derives the PostgreSQL instance its share sits on (decision [270], `crates/catalog/src/lib.rs:55-59` at `HEAD`)
- Under `hosting: 'vendor'` cache, stream, queue, and database are refused with the five vendors `crates/providers` holds (decision [450])

Shapes with a cache and no PostgreSQL instance, each a backend the specs allow:

| [INDEX] | [SHAPE]                             | [REQUESTS]                  | [INSTANCES]            | [KEPT_DATA_TODAY]                       |
| :-----: | :---------------------------------- | :-------------------------- | :--------------------- | :-------------------------------------- |
|  [01]   | API over a third party's service    | `cache()`                   | `valkey-cache`         | None: every key can be evicted          |
|  [02]   | Worker fleet on a stream            | `stream()`, maybe `cache()` | `valkey-stream`, cache | Stream instance holds kept keys unasked |
|  [03]   | Static pages                        | None                        | None                   | None                                    |
|  [04]   | Worker fleet on a queue or schedule | `queue()`                   | PostgreSQL             | A table                                 |

- Row [04] holds a database because the queue's default member is PostgreSQL, so any backend with background work on a queue holds one
- `@upstash/ratelimit` `v2.2.2` names serverless functions on Vercel and AWS Lambda as its place and keeps counts in Redis alone (`upstash/ratelimit-js` `README.md:10-13, 40-54`), a peer case of row [01]

## [04]-[PEERS]

What each peer offers for key-value data, what it keeps, and what a consumer writes:

| [INDEX] | [PEER]                | [OFFERS]                                            | [PERSISTED]                           | [EVICTION_DEFAULT]               | [CONSUMER_WRITES]                                     |
| :-----: | :-------------------- | :-------------------------------------------------- | :------------------------------------ | :------------------------------- | :---------------------------------------------------- |
|  [01]   | Cloudflare Workers KV | Namespace, eventually consistent                    | Yes, central stores                   | None; TTL per key                | `new sst.cloudflare.Kv(...)` or a binding             |
|  [02]   | Durable Objects       | KV API over the object's SQLite                     | Yes, transactional                    | None                             | `ctx.storage.kv.put` inside one object                |
|  [03]   | Deno KV               | Database engine on Deno Deploy                      | Yes, FoundationDB in production       | None                             | `Deno.openKv()`                                       |
|  [04]   | Vercel                | Marketplace Redis; Vercel KV gone                   | Provider's                            | Provider's                       | A Marketplace integration, variables injected         |
|  [05]   | Upstash Redis         | Redis protocol over HTTP and TCP                    | Always, memory and block storage      | Off: writes refused when full    | Database with eviction on or off                      |
|  [06]   | Render Key Value      | Redis-compatible instance                           | `journal-snapshot` on paid, none free | `allkeys-lru`                    | `maxmemoryPolicy`, `persistenceMode` in `render.yaml` |
|  [07]   | Railway               | `redis` image template with a volume                | Image's own settings                  | Image's own                      | A template service                                    |
|  [08]   | Fly                   | Upstash for Redis in the organization               | Upstash's                             | Off, a choice at create          | `fly redis create`, `fly redis update`                |
|  [09]   | Encore                | `CacheCluster` with `evictionPolicy`                | Not stated                            | `allkeys-lru`                    | `new CacheCluster(name, { evictionPolicy })`          |
|  [10]   | SST                   | `sst.aws.Redis` on ElastiCache; `sst.cloudflare.Kv` | ElastiCache's                         | AWS group: `volatile-lru`        | `parameters: { "maxmemory-policy": ... }`             |
|  [11]   | Convex                | Tables; components keep state in tables             | Yes                                   | None                             | A table, or a component such as its rate limiter      |
|  [12]   | Supabase              | PostgreSQL; a Redis foreign data wrapper            | PostgreSQL's                          | None                             | A table                                               |
|  [13]   | Coolify               | Redis, KeyDB, Dragonfly services                    | `--appendonly yes`                    | Server default, no `maxmemory`   | A service in its dashboard                            |
|  [14]   | Dokku                 | `dokku-redis` service                               | Server defaults: RDB snapshots        | Server default unless memory set | `dokku redis:create`, `redis:link`                    |
|  [15]   | Kamal                 | Accessory: any image with a directory               | Image's own settings                  | Image's own                      | `accessories: redis: { image, directories }`          |

Sources by row:
- [01]: KV "is eventually consistent", changes "may take up to 60 seconds or more" to reach other locations, and takes one write per second per key (`developers.cloudflare.com/kv/concepts/how-kv-works`, `/kv/reference/faq`); Cloudflare recommends KV for session data and configuration (`/workers/platform/storage-options`)
- [02]: storage is "transactional and strongly consistent", and KV methods write a hidden SQLite table `__cf_kv` (`developers.cloudflare.com/durable-objects/api/sqlite-storage-api`)
- [03]: Deno KV is one of two engines of Deploy's databases feature, backed by FoundationDB in production, still behind `--unstable-kv` in the CLI, and its quick start page carries the banner "Deno Deploy will be sunset in April 2027" (`docs.deno.com/deploy/reference/databases`, `/deploy/kv`)
- [04]: "Vercel KV is no longer available", and existing stores moved to Upstash Redis in December 2024 (`vercel.com/docs/redis`)
- [05]: "persistence is always enabled", and "by default eviction is disabled, and Upstash Redis will reject write operations once the maximum data size limit has been reached"; its one eviction algorithm prefers keys with a TTL and then takes any key (`upstash.com/docs/redis/features/durability`, `/features/eviction`)
- [06]: `maxmemoryPolicy` defaults to `allkeys-lru`, `persistenceMode` to `journal-snapshot` on a paid instance, free instances hold no persistence, and Render recommends `noeviction` for job queues (`render.com/docs/key-value`, `/docs/blueprint-spec`, `api-docs.render.com/reference/create-key-value`)
- [07]: a single node from the `redis` image, with backups as a separate feature (`docs.railway.com/databases/redis`)
- [08]: "By default: writes are rejected once the database reaches its maximum size", and eviction removes TTL keys first, then any key (`fly.io/redis`)
- [09]: `EvictionPolicy` lists all eight Redis policies, `noeviction` among them, with `allkeys-lru` the default (`encoredev/encore@v1.58.10:runtimes/js/encore.dev/storage/cache/cluster.ts:7-25`); each cluster is its own Redis instance, and local development keeps 100 keys and purges at random "to simulate the ephemeral, transient nature of caches" (`encore.dev/docs/go/primitives/caching`); no durable form was found in its docs or `runtimes` tree
- [10]: `engine` is `redis` or `valkey`, and `parameters` overrides the group with `noeviction` as its example (`sst/sst@v4.17.2:platform/src/components/aws/redis.ts:21-32, 105-117`); AWS's default parameter group "uses `volatile-lru`, which evicts only keys with a time to live" (`docs.aws.amazon.com/AmazonElastiCache/latest/dg/ParameterGroups.Engine.html`)
- [11]: components store data in tables that "commit transactionally", and its rate limiter evaluates "within the same transaction as your business logic" (`docs.convex.dev/components/understanding`, `convex.dev/components/rate-limiter`)
- [12]: a search of `supabase.com` for a key-value store found the Redis wrapper alone, which reads Redis from PostgreSQL (`supabase.com/docs/guides/database/extensions/wrappers/redis`)
- [13]: `redis-server --requirepass … --appendonly yes` when no configuration is given (`coollabsio/coolify@v4.7.6:app/Actions/Database/StartRedis.php:307`)
- [14]: the seeded `redis.conf` holds `requirepass` alone, and `--maxmemory` is passed only when the service has a memory limit (`dokku/dokku-redis@2.7.0:datastore/redis/docker-compose.yml:9-20, 55-57`)
- [15]: Rails' generated `deploy.yml` comments a `redis` accessory of `valkey/valkey:8` with `data:/data` (`railties/lib/rails/generators/rails/app/templates/config/deploy.yml.tt:130-135`)

- Every hosted store built for key-value data (rows [01] to [03], [05], [08]) keeps its data and evicts nothing unless asked
- Every Redis offer that is an instance (rows [06], [07], [09], [10], [13] to [15]) is one instance with one policy, and the consumer picks between cache and kept settings per instance
- No peer read offers kept keys and evicting keys as two requests on one instance

## [05]-[VALKEY]

What one Valkey 9.2.0 instance gives kept data:

| [INDEX] | [FACT]                                                                                                                       | [SOURCE]                                                    |
| :-----: | :--------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------- |
|  [01]   | `maxmemory`, `maxmemory-policy`, and `maxmemory-samples` are each one value per server; no setting is per database or prefix | `V:src/config.c:3556, 3600, 3668`, `V:src/server.h:2380`    |
|  [02]   | `volatile-lru`, `-lfu`, `-random`, and `-ttl` evict "only keys with an expire set"; `allkeys-*` evict any key                | `V:valkey.conf:1426-1433`, `V:src/evict.c:505-508, 535-538` |
|  [03]   | Under any policy, with nothing it may evict, a write that needs memory answers `-OOM` (`SET`, `INCR`, `HSET`, `EXEC`)        | `V:valkey.conf:1441-1446`; trial [01]                       |
|  [04]   | ACL `db=` rules (since 9.1.0) hold a user to database numbers, and `~pattern` to a prefix; neither bounds memory or policy   | `research/parts.md` section 05.4 [01], [07]                 |
|  [05]   | No ACL rule or setting requires a client to set a TTL on a key it writes                                                     | `V:src/acl.c` holds no word `expire` or `ttl`               |
|  [06]   | `volatile-*` evicts a kept key that holds a TTL: sessions, locks, and idempotency keys are such keys                         | Row [02]; trial [03]                                        |
|  [07]   | `appendfsync everysec` loses up to one second; `no-appendfsync-on-rewrite yes` raises that to "up to 30 seconds"             | `V:valkey.conf:1722-1746, 1748-1768`                        |
|  [08]   | A restart loads about 100 MB of data in about one second here, from AOF commands and from an RDB base alike                  | Trial [04]                                                  |
|  [09]   | `everysec` cost 24% of `SET` throughput here and `always` 72%, against no AOF                                                | Trial [04]                                                  |

The stream instance of decision [264] runs `appendonly yes`, `appendfsync everysec`, `maxmemory-policy noeviction`, `maxmemory 1gb`, and `save ""`:
- Those settings keep every key, with or without a TTL, until its TTL passes or a client deletes it, and refuse writes with `-OOM` when full (row [03])
- A kept-data share on that instance is the cache share of decision [279] on another instance: an ACL user on a prefix, saved by `ACL SAVE`
- Kept data and streams on it share one `maxmemory`, so either filling it refuses writes of both
- `behind/stores.md` P1's backup of the stream instance (`BGREWRITEAOF`, then `appendonlydir`) covers any key on it
- Under `hosting: 'vendor'` the stream category is a server alone (`DESIGN.md` section 06.1 row [08]), where Upstash and Render each sell a kept Redis-protocol store (section 04 rows [05], [06])

One instance with `volatile-lru`, `appendonly yes`, and a cache share beside a kept share holds each kept key that has no TTL, evicts each cache key, and once no key with a TTL is left refuses every write of both shares (trial [01]); a kept key that has a TTL is evicted beside cache keys (trial [03]); `volatile-ttl` evicts nearest expiry first, so kept keys with longer TTLs than every cache key stayed in trial [03], an ordering a writer of the cache share controls.

## [06]-[TRIALS]

Each trial ran a container named `zirbana-trial-dkv-<case>` from the pin, removed after:

| [INDEX] | [SETTINGS]                                                                | [RUN]                                                                                                                                                                   | [PRINTED]                                                                                                                                         |
| :-----: | :------------------------------------------------------------------------ | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------ |
|  [01]   | `--maxmemory 8mb --maxmemory-policy volatile-lru --appendonly yes`        | 200 `SET kept:<n>` of 1 KB, then 20,000 `SET cache:<n> … EX 3600`, then 19,800 kept                                                                                     | 200 of 200 kept, 6,275 cache keys, `evicted_keys:13707`; then 6,598 kept, 0 cache, 13,402 errors                                                  |
|  [02]   | Same, full of kept keys                                                   | `SET kept:big<n>` of 20 KB, `SET cache:x v EX 60`, `HSET h f v`                                                                                                         | `OOM command not allowed when used memory > 'maxmemory'.` to each; `GET` and `DEL` answered                                                       |
|  [03]   | Same                                                                      | `docker restart`, then `--scan --pattern 'kept:*'`                                                                                                                      | 6,598 kept keys, `EXISTS kept:1` 1                                                                                                                |
|  [04]   | `--maxmemory 8mb --maxmemory-policy allkeys-lru`, no AOF (decision [263]) | Same writes as the first row of [01]                                                                                                                                    | 0 of 200 kept, `evicted_keys:13686`; after a restart `DBSIZE` 0                                                                                   |
|  [05]   | `--maxmemory 8mb`, `volatile-lru`, then `volatile-ttl`                    | 200 `SET session:<n> … EX 86400`, then 20,000 `SET cache:<n> … EX 3600`                                                                                                 | `volatile-lru`: 0 of 200 sessions left; `volatile-ttl`: 200 of 200 left                                                                           |
|  [06]   | `--appendonly yes --appendfsync everysec`, a volume at `/data`            | `valkey-benchmark -t set -n 1000000 -r 1000000 -d 100 -P 16`, restart, `BGREWRITEAOF`, restart                                                                          | 631,877 keys, 101.75 MB; `DB loaded from append only file: 0.913 seconds` from a 46 MB base and 74 MB INCR; 1.021 s from a 76 MB RDB base         |
|  [07]   | Same instance, `CONFIG SET` between runs                                  | `valkey-benchmark -t set -n 200000 -r 100000 -d 100 -c 50 --csv`                                                                                                        | No AOF 23,832 rps, p50 0.383 ms; `everysec` 18,065 rps, p50 0.447 ms; `always` 6,789 rps, p50 2.983 ms                                            |
|  [08]   | PostgreSQL 19.0, `synchronous_commit on`; Valkey with AOF `everysec`      | `pgbench -c 50 -j 4 -T 15` of `INSERT INTO kv … ON CONFLICT (k) DO UPDATE SET v = kv.v + 1 RETURNING v` over 10,000 keys; `valkey-benchmark -c 50 INCR rl:__rand_int__` | Logged table 4,126 tps on first fill and 22,848 tps on a second run, average 12.1 and 2.2 ms; unlogged 8,111 tps; Valkey 68,058 rps, p50 0.279 ms |

- Trial [01]'s third row shows the AOF kept every kept key across a restart, and trial [02]'s shows the cache settings keep none
- Trial [05] ran once per form on a guest shared with other containers, and the two logged runs differ by a factor of five, so its numbers order the stores and measure neither

## [07]-[FORMS]

Each form the request can take, written in the sketch form of `SHAPE.md` section 03.3:

| [INDEX] | [FORM]                           | [SKETCH_LINE]                                   | [SELF_HOSTED]                                   | [VENDOR]                                         |
| :-----: | :------------------------------- | :---------------------------------------------- | :---------------------------------------------- | :----------------------------------------------- |
|  [01]   | Field of `cache`                 | `sessions: cache({ durable: true })`            | A second Valkey instance or the stream instance | Upstash with eviction off; Render `noeviction`   |
|  [02]   | Request of its own               | `sessions: <word>()`                            | Its own instance or the stream instance         | Same as [01]                                     |
|  [03]   | `cache()` and a database table   | `db: postgres({ structure: './sql' })`, a table | PostgreSQL instance                             | A hosted PostgreSQL, none today (decision [450]) |
|  [04]   | Kept keys on the stream instance | Form [01] or [02], placed there by the catalog  | `valkey-stream`                                 | None: stream is a server alone                   |

What each costs the engine, read against `HEAD`:
- Form [01]: `Request::Cache` is a unit variant (`crates/document/src/app.rs`) and becomes a struct with a field; `interface` maps a `Category` to one instance (`crates/catalog/src/lib.rs:49-59`), so a field that moves a share to another instance makes `interface` read the request, and decision [109]'s one derived instance per category and member gains a second Valkey instance in one category
- Form [02]: one `Category` variant, one `Request` variant, and one `interface` row with cache's properties (`HOST`, `PORT`, `USER`, `PASSWORD`, `PREFIX`, `URL`); its builder, schema, and each language's accessor are generated; its share procedure is decision [279]'s; `DESIGN.md:244` at `HEAD` already names "a document or key-value store" as "a separate category that stays empty until an app requests it"
- Form [03]: no engine code; the consumer writes a table, its upsert, and a `DELETE` of expired rows run by a worker schedule (section 01), and a backend of section 03 rows [01] and [02] gains a PostgreSQL instance for it
- Form [04]: `Category::Queue` already places its share on another category's instance, `(Category::RelationalDatabase, Member::Postgres)` (`crates/catalog/src/lib.rs:58`), so a kept category placed on `(Category::Stream, Member::Valkey)` is one row of that form; decision [270]'s instance name `valkey-stream` then names an instance that holds kept keys too

## [08]-[CONTRADICTIONS]

| [INDEX] | [LINE]                                            | [SAYS]                                                           | [FACT]                                                                                                                                                                                                                                             |
| :-----: | :------------------------------------------------ | :--------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `DESIGN.md:359` at `HEAD`, `research/parts.md:53` | Eviction and durability conflict in one instance                 | `volatile-*` keeps kept keys with no TTL beside evicted ones (trial [01]); the conflict is one policy per server that selects by TTL, so kept keys with a TTL are evicted (trial [03]) and kept keys with none can fill the server for both shares |
|  [02]   | `DESIGN.md:359` at `HEAD`                         | Durable key-value data includes job state                        | This product's job state is the queue, a pgmq share on PostgreSQL (`DESIGN.md` section 06.5)                                                                                                                                                       |
|  [03]   | `research/phase-06-plan.md:258` at `HEAD`         | The stream instance's settings serve kept data from the same pin | They do (section 05), and the share holds no vendor form while the stream category is a server alone, and shares the stream's one `maxmemory 1gb`                                                                                                  |

## [09]-[UNVERIFIED]

- Unverified: how often backends of one machine to a few keep key-value data apart from their database; no survey was found, and section 01 rests on framework defaults and documentation
- Unverified: Railway's Redis template command and its persistence settings, settled by reading the template's service source on `railway.com/template`
- Unverified: whether ElastiCache's Valkey engine, which SST's `sst.aws.Redis` creates, takes an AOF setting, settled by its parameter group reference for Valkey 8
- Unverified: whether Upstash serves Valkey's `IFEQ` and `DELEX`, which a kept share of locks would send, settled by its command compatibility page
- Unverified: the date and scope of the Deno Deploy sunset banner, settled by Deno's own announcement
- Unverified: trial [04] and [05] numbers on a machine of the `machine` form, settled by the same commands on a Hetzner `cx23` with a local disk
