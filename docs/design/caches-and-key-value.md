# [CACHES_AND_KEY_VALUE]

Stores that speak the Redis protocol. `cache()` holds what an app can rebuild, `keyValue()` holds sessions, locks and counters it cannot.

## [01]-[REQUEST]

```ts
const web = app('web', node('./apps/web'), {
    resources: { pages: cache(), sessions: keyValue() },
});

environment('production', {
    services: {
        cache: aws.elastiCache({ nodeType: 'cache.m7g.large' }),
        keyValue: selfHosted.valkey({ on: [box1, box2], memory: '4GiB', durability: 'replicated' }),
    },
});
```

- Apps read `PAGES_URL` and `PAGES_PREFIX`, and every key and channel starts with that prefix on every supplier
- `PAGES_URL` uses `redis://` locally and `rediss://` where the supplier offers TLS
- Requests without a service value each run their own server. One service value is one shared server
- `cache` and `keyValue` never share a server, since a server has one `maxmemory-policy` and `volatile-*` evicts sessions that carry a TTL

## [02]-[SUPPLIERS]

| [INDEX] | [VALUE]                 | [CACHE] | [KEY_VALUE]                                       | [ACCESS]                    |
| :-----: | :---------------------- | :------ | :------------------------------------------------ | :-------------------------- |
|  [01]   | `selfHosted.valkey()`   | Yes     | Append-only file, replicas                        | ACL user                    |
|  [02]   | `selfHosted.redis()`    | Yes     | Append-only file, replicas                        | ACL user                    |
|  [03]   | `aws.elastiCache()`     | Yes     | Node-based Valkey with its multi-zone log         | RBAC user and user group    |
|  [04]   | `aws.memoryDb()`        | No      | Multi-zone log                                    | ACL user                    |
|  [05]   | `google.memorystore()`  | Yes     | AOF persistence                                   | IAM token                   |
|  [06]   | `azure.managedRedis()`  | Yes     | AOF each second on the replica, high availability | Access key, one per request |
|  [07]   | `digitalocean.valkey()` | Yes     | Refused, no append-only file                      | ACL user                    |
|  [08]   | `upstash.redis()`       | Yes     | Persistent storage                                | Password, one per request   |

- Suppliers with one credential per server take one server for each request
- Machine agents hold the login where a supplier's token expires, and `PAGES_URL` names the agent
- Azure databases use `clusteringPolicy: NoCluster` up to 25 GB, since `OSSCluster` refuses commands that span shards
- Plans check the commands an app's request can use against the supplier's engine and version, and name each absent one

## [03]-[SERVER]

| [INDEX] | [SETTING]          | [CACHE]       | [KEY_VALUE]   |
| :-----: | :----------------- | :------------ | :------------ |
|  [01]   | `maxmemory`        | 75% of memory | 75% of memory |
|  [02]   | `maxmemory-policy` | `allkeys-lru` | `noeviction`  |
|  [03]   | `appendonly`       | `no`          | `yes`         |
|  [04]   | `appendfsync`      | None          | `everysec`    |
|  [05]   | `save`             | `""`          | `""`          |

- `memory` is the container's limit, and placement supplies it where the service value states none
- Placement reserves a key-value server's dataset a second time, since an append-only rewrite copies pages under write load
- Full key-value servers answer `-OOM`, and no acknowledged key is evicted
- Readiness is `valkey-cli -e ping` with the password. `ping` without `-e` exits 0 while the server loads or refuses the login

`durability` states which acknowledged writes a failure can lose:

| [INDEX] | [VALUE]        | [SELF_HOSTED]                          | [LOSS]                                    |
| :-----: | :------------- | :------------------------------------- | :---------------------------------------- |
|  [01]   | `'second'`     | `appendfsync everysec`, the default    | Last second on a host crash               |
|  [02]   | `'always'`     | `appendfsync always`                   | Nothing while the disk survives           |
|  [03]   | `'replicated'` | Replica, and `min-replicas-to-write 1` | Writes of the last second before failover |

ElastiCache maps `'second'` to asynchronous durability, which can lose 10 seconds, and `'replicated'` to synchronous writes. Plans print the supplier's own bound beside the stated value.

## [04]-[ACCESS]

Each request is a user limited to `~<prefix>:* &<prefix>:*`:
- `:` ends the prefix, which keeps `orders` from matching `orders2`
- Users hold reads, writes, connections, transactions, scripts and pub/sub without `@dangerous`
- Commands naming keys of other users are refused: `SCAN`, `RANDOMKEY`, `DBSIZE`, `PUBSUB` and tracking
- `INFO` stays granted, since Valkey GLIDE refuses to connect and `ioredis` warns without it
- Plans compare `ACL LIST` with the wanted rules, and one transaction of `ACL SETUSER` ends in `ACL SAVE`
- Replication copies no ACL command, and each replica receives the same transaction
- `ACL DELUSER` removes a user and closes its connections
- Rotation gives the user both passwords, replaces the variable in every process and removes the older password

## [05]-[OPERATIONS]

| [INDEX] | [EVENT]           | [ENGINE]                                                                                        |
| :-----: | :---------------- | :---------------------------------------------------------------------------------------------- |
|  [01]   | Create            | Generates the default user's password before first start, then starts, then adds users          |
|  [02]   | Changed setting   | `CONFIG SET` where the server accepts it, else a restart in `maintenance` hours                 |
|  [03]   | Smaller `memory`  | Refused for key-value data larger than the new `maxmemory`                                      |
|  [04]   | Added replica     | `REPLICAOF` with `primaryuser`, full copy, own append-only file                                 |
|  [05]   | Lost primary      | Replica with the highest offset promotes under the lease that PostgreSQL standbys use           |
|  [06]   | Lost replica      | After one lease `min-replicas-to-write` becomes 0, and 1 again when a replica streams           |
|  [07]   | Raised major      | New image over the same volume after a backup. Older majors refuse its files, which plans state |
|  [08]   | Removed cache     | Deletes server and volume                                                                       |
|  [09]   | Removed key-value | Stops the server and keeps its volume and backups                                               |

Methods of a key-value move follow the pair:

| [INDEX] | [PAIR]                                        | [METHOD]                                                                 |
| :-----: | :-------------------------------------------- | :----------------------------------------------------------------------- |
|  [01]   | Self-hosted Valkey to Valkey                  | `REPLICAOF`, then `FAILOVER` and `CLIENT KILL TYPE normal` on the source |
|  [02]   | Self-hosted Valkey to ElastiCache or MemoryDB | Write fence, snapshot into S3, new server from that file                 |
|  [03]   | Any other pair                                | `SCAN` copy by type with `PEXPIREAT`, repeated behind a write fence      |

Valkey refuses RDB versions 12 to 79 under `rdb-version-check strict`, which excludes files from Redis 7.4 and later. Caches move by starting empty, and plans state the cold start.

## [06]-[CLUSTER]

`shards` on a service value splits keys over primaries by hash slot. Apps then need a cluster client and one hash tag (`{tenant}`) for keys used together, and the plan states both. Changing `shards` moves slots with Valkey's atomic slot migration while requests continue.
