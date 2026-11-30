# [VALKEY]

Valkey member of the cache and key-value store categories: its requests, server, shares, forms, backup, restore, and major upgrade.

Valkey is the member of cache and of key-value data, one image pin serving both. Redis is a product of the cache category, a data structure server for key-value workloads over a network, and Valkey forked from it before Redis changed its license.

## [01]-[REQUESTS]

- Apps state `cache()` or `kv()` under `needs` and receive an address, a credential, and a key prefix
- Cache requests are the same row under a self-hosted and a hosted form, since app code makes no distinction, and no field exists for one side alone
- Valkey's member module states each category's interface (the Redis protocol), memory limit, eviction, and persistence
- Environments state which form serves each category by one value under `forms` of the backend or the environment
- `cache()` keys can be evicted at any time
- `kv()` requests hold data kept until its time passes or a client deletes it, never evicted: sessions, locks, and idempotency keys
- Every app's `cache()` shares one Valkey server, and each `kv()` request takes a Valkey server of its own that no other request or cache shares
- Valkey servers hold one `maxmemory-policy` each, and each `volatile-*` policy evicts by expiry alone
- Caches beside kept keys would therefore evict each kept key holding a TTL, sessions and locks among them
- Kept requests on one server would refuse each other's writes once one fills its memory, so each takes its own limit and its own failure
- Valkey serves no stream: a stream is a log on PostgreSQL, and job state is the queue's
- Valkey Search grows the image from 199 to 524 MB and runs no forkless save, so search stays PostgreSQL's

## [02]-[SERVER]

Valkey runs its official image by digest, configured by command arguments, variables, files on its volume, and `CONFIG SET` alone, with no image of this repository: the image takes its whole configuration that way, and an image per member adds a build and a registry for no setting.

- Command is `valkey-server --aclfile /data/users.acl --dir /data`, then the settings of its category, on port 6379 with its volume at `/data`
- `/data/users.acl`, owned by uid and gid 999, holds the default user, the telemetry user, the backup user, and each share's user, written as the next section states
- Under `'cluster'` the file is a Secret of the instance mounted at `/etc/valkey`, `--aclfile` naming `/etc/valkey/users.acl`, so a rescheduled pod with no volume starts with every user
- Default user's line is `user default on #<sha256 of a generated password> ~* &* +@all`, ended by a newline
- `nopass` default users serve any client, so the generated password guards the server from its first start
- Container variable `VALKEYCLI_AUTH` holds that password, and readiness is `{ exec: ['valkey-cli', '-s', '/tmp/valkey.sock', '-e', 'ping'] }`
- Server listens on `--unixsocket /tmp/valkey.sock` beside its port, so Docker's health check opens no TCP connection a sweep would count as traffic
- `PING` answers `-LOADING` while a dataset loads, where a TCP accept passes and every share command answers `-LOADING`
- `valkey-cli ping` exits 0 under `-NOAUTH`, `WRONGPASS`, and `-LOADING`, where `-e` exits 1 under each

Each category's server runs its own settings:

| [INDEX] | [SETTING]          | [CACHE]                         | [KEY_VALUE]                     |
| :-----: | :----------------- | :------------------------------ | :------------------------------ |
|  [01]   | `maxmemory`        | 75 percent of its memory budget | 75 percent of its memory budget |
|  [02]   | `maxmemory-policy` | `allkeys-lru`                   | `noeviction`                    |
|  [03]   | `appendonly`       | `no`                            | `yes`                           |
|  [04]   | `appendfsync`      | Valkey's own                    | `everysec`                      |
|  [05]   | `save`             | `""`                            | `""`                            |

- Caches hold nothing they cannot rebuild, and with no limit the host's out-of-memory killer evicts in Valkey's place
- Full key-value servers refuse a write with `-OOM`, which its sender sees, and never evict a kept key
- Container's memory limit is its memory budget, which placement records as it does PostgreSQL's
- Quarter above `maxmemory` holds client buffers and fragmentation
- Valkey 9.2 forks every append-only rewrite, and its forkless save covers RDB alone
- Rewrites under heavy writes copy up to the whole dataset, so placement reserves a key-value server its budget and its `maxmemory` again
- Container's memory limit for a key-value server is that reservation, so a rewrite meets no limit its dataset fits under
- `maxclients` stays Valkey's 10000, which Valkey raises its own file limit to hold
- With no limit the kernel kills a key-value server and the append-only file loses its last second, and a fixed `maxmemory` ignores the machine
- Settings Valkey takes by `CONFIG SET` change at the apply, `maxmemory` among them, and a setting it fixes at start recreates inside the window
- Valkey states its telemetry as an ACL user allowed `info` alone, read by the Collector's `redis` receiver

## [03]-[SHARES]

Each share of either category is an ACL user named by its spelling `n`, with key prefix `n:`, and its rules are `on #<sha256 of its password> ~n:* &n:* +@all -@admin -@dangerous +info`. The share procedure renders the users' file whole, every user's line in name order, and a user no request wants keeps its line with `off`. Its module connects to each server of the instance, primary and every replica, as `default`, a port that refuses or answers nothing failing apart from a refused login, and observes both the file's bytes and `ACL LIST`, the users that server holds in memory. Valkey replicates no ACL command, so each server takes the file and its own `ACL LOAD`.

- File bytes differing from the rendered ones -> the file written as PgBouncer's `limits.ini` is, or its Secret replaced, then `ACL LOAD` once the server reads them
- `ACL LIST` differing from the file, a user set by hand -> `ACL LOAD`
- Both equal -> nothing, so an unchanged instance plans no operation
- `ACL LOAD` takes the whole file or none of it, so a malformed line changes no user, and it fails naming the line
- User newly `off` -> `CLIENT KILL USER <user>`, since `off` refuses new authentication and leaves open connections served

- Separator `:` keeps `~n:*` from matching another share whose spelling begins with `n`
- `+@all` less admin and dangerous commands serves transactions and scripts, which a list of `+@read +@write` fails
- GLIDE, the Valkey organization's client, runs `INFO REPLICATION` as it connects and refuses to connect without `INFO`, which `-@dangerous` removes
- `ioredis` and `iovalkey` warn on every connect without `INFO` that their ready check failed
- `INFO` shows a share user the server's version, clients, memory, persistence, replication role, and command and error counts
- `INFO` also shows each database's count of keys, and no key name, value, or credential
- Shares publish and subscribe on channels under their prefix, as `&n:*` grants, which the generated doc comment of `cache` states
- Each user's line holds its record's password, both old and new through a rotation's overlap, so a retired password leaves no login valid
- Rotations change the file and its `ACL LOAD` alone, since a password `ACL SETUSER` adds lives in memory and the next `ACL LOAD` drops it
- File is the users' one record, so a restart by Docker's restart policy or a rescheduled pod loads every user the last apply wrote
- Member module writes no share user: `shares` writes each one after the server's gate
- Each call is bounded by 30 seconds, a timeout failing as stalled and a refusal as refused, both naming the whole command (`ACL LOAD`)

## [04]-[FORMS]

`replicas` of a `place` row placing a Valkey instance counts its primary and its replicas, one by default:
- Replicas follow by `REPLICAOF` over the private network, and their writes are refused
- Replicas authenticate to their primary as `default` through `primaryuser` and `primaryauth`, since the generated password refuses an unauthenticated replica
- Key-value replicas write their own append-only file, so a promoted replica keeps its durability
- Failover is PostgreSQL's: the instance manager holds the primary's lease, and the replica of highest replication offset promotes by `REPLICAOF NO ONE`
- Promotion repoints every other replica at the new primary by `REPLICAOF`, and an old primary rejoins as a replica once it starts again
- Replication is asynchronous, so key-value primaries take `min-replicas-to-write 1` and `min-replicas-max-lag 1` while a replica streams, refusing writes a second after losing every replica
- Instance manager sets `min-replicas-to-write 0` once no replica answered for one lease, and 1 once one streams again, so a lost replica stops no write
- PostgreSQL's synchronous quorum drops an absent standby the same way
- Failovers so lose at most the writes of the second before their primary lost its replicas
- `<instance>.part.internal` answers the primary, so a failover changes no connection value

| [INDEX] | [FORM]          | [CACHE]                                       | [KEY_VALUE]                                    |
| :-----: | :-------------- | :-------------------------------------------- | :--------------------------------------------- |
|  [01]   | `machine`       | Container of the image, no volume kept        | Container of the image, one volume per request |
|  [02]   | `cluster`       | StatefulSet of the image                      | StatefulSet of the image, one volume claim     |
|  [03]   | `aiven.cache()` | Aiven for Valkey service, its users per share | None                                           |
|  [04]   | `azure.redis()` | None                                          | Azure Managed Redis cache per request          |

`aiven.cache()`:
- Aiven for Valkey under `valkey_maxmemory_policy` `allkeys-lru` and `valkey_persistence` `off`
- Each share is a service user through Aiven's API, its password read back under `include_secrets`, so no credential is returned once alone
- Its service is named `<backend>-<environment>-<instance>` in its project, its mark the service's tags
- Aiven's maintenance window takes the environment's window weekday of fewest writes, at the window's start
- Aiven for Valkey's `valkey_persistence` takes `off` or `rdb` and no append-only file, so it serves no `kv()`

`azure.redis()`, Azure Managed Redis, serves `kv()` as its self-hosted form does: never evicting, its append-only file written each second:
- Each `kv()` request is one cache through the generated Microsoft.Cache client, a cluster and its one database, its tags its ownership mark
- Its database takes `evictionPolicy` `NoEviction`, AOF persistence, and high availability, which AOF requires and which writes the file on the replica
- Its database takes `clusteringPolicy` `NoCluster`, since the default `OSSCluster` splits keys across shards and refuses a command or script spanning shards
- `NoCluster` holds up to 25 GB, and a request whose memory budget passes it takes its self-hosted form, which `plan` prints
- Its database takes `accessKeysAuthentication` `Enabled`, since the default `Disabled` admits Entra ID alone, and its access key is the request's `PASSWORD` for user `default`
- Its port takes TLS, and its cluster's `firewallRules` of API version `2026-10-01-preview`, the one holding them, open it to the environment's machines' IPv4 addresses alone
- Access keys read back by `Databases_ListKeys`, so no credential is returned once alone
- `PREFIX` stays `n:` as on every form, so app code reads alike
- Daily backup is its database's export through a SAS URI the engine signs, into a blob container of a storage account made beside the cache
- That account holds no storage firewall, which export refuses, and the engine's transfer copies each export into the backup target
- Restore imports a chosen export into a new cache, which `Cutover` puts in place of the old
- It speaks Redis's protocol at Redis 8.2, its newest, holds no Valkey major, and its vendor runs its upgrades, as R2 runs its own
- Requests under it hold the commands Redis 8.2 and Valkey 9 both serve a share user, listed by the generated doc comment of `kv`
- Moves between forms so keep every command a request uses
- Moves between it and a self-hosted server copy every key `SCAN` finds behind a fence of the request's writes, each by its type's commands
- Each copied key keeps its expiry by `PEXPIRETIME` and `PEXPIREAT`, since Azure Managed Redis takes no `REPLICAOF` or `MIGRATE` and neither side reads the other's RDB file or `DUMP` payload

## [05]-[BACKUP_AND_RESTORE]

- Cache servers hold nothing to back up, and a recreate starts them empty
- Each key-value server's daily `valkey-cli --rdb` takes one consistent snapshot over the replication protocol
- That snapshot reads no file of the volume, so one method serves every `scheduling` value
- Restore starts a new server of the same major from a chosen RDB file on its volume, then makes each share user again from the unit's record
- Append-only files stay the server's own durability between backups, and no backup copies `appendonlydir`, which a rewrite changes under a copy

## [06]-[MAJOR_UPGRADE]

- Each `kv()` instance holds its Valkey major, 9 at this release, until a writer raises `major`
- Caches hold no major and rise with the catalog
- New majors load every earlier major's RDB and append-only files as written, so its upgrade converts nothing
- Older majors refuse a newer RDB under `rdb-version-check` `strict`, its default, so no upgrade returns to an earlier major
- `strict` also refuses the RDB versions 12 to 79 Redis 7.4 and later write, and `RESTORE` checks the same version, so no Redis file or payload loads into Valkey
- Raised `major` values recreate the server from the new major's image over the same volume inside the window, after its newest backup
- Valkey 9.2 writes RDB version 81 under header `VALKEY081`, 9.0 and 9.1 wrote 80 under `VALKEY080`, and 7.2 and 8 wrote 11 under `REDIS0011`
