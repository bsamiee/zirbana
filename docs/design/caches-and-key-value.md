# [CACHES_AND_KEY_VALUE]

Use `cache()` for keys the app can rebuild and `kv()` for keys that must survive restarts. Both use the Redis protocol. Valkey serves them by default. Set `selfHosted: ['redis']` in an environment or in `local(...)` to use Redis.

## [01]-[CONNECTION]

Give a Redis client the generated `url` and prepend the connection's `prefix` to every key and channel. The prefix belongs to the namespace. During [rotation](security.md#041-rotation), the former and replacement logins use that same prefix. Connections use no TLS. App logins can access only their own prefix. Commands that span prefixes, including `SCAN`, `KEYS` and `FLUSHALL`, fail with `NOPERM`.

Each request gets a server by default. Assign requests to an [`instance`](../SHAPE.md#012-environments) to share a server with separate logins and prefixes. Eviction and persistence apply to the whole server, so a cache and a durable store need separate instances. One app can evict another's cached keys or exhaust space for its durable writes.

## [02]-[LIMITS]

| [INDEX] | [SERVER]            | [CACHE]                        | [KEY_VALUE]                               |
| :-----: | :------------------ | :----------------------------- | :---------------------------------------- |
|  [01]   | Default `maxmemory` | 512 MiB                        | 1 GiB                                     |
|  [02]   | At the limit        | Evicts keys with `allkeys-lru` | Returns `OOM` for writes that need memory |
|  [03]   | Persistence         | Starts empty                   | Append-only file, synced once a second    |

Caches [sample keys](https://valkey.io/topics/lru-cache/) and evict the least recently used, even keys without expiry. A full durable store can read and delete keys. Compare memory with `maxmemory` in `zirbana metrics production`.

Set `cpus` to limit CPU use. An explicit `memory` sets both `maxmemory` and the container limit. Buffers and snapshots can push the process past the container limit even when the dataset fits.

## [03]-[LOSS_AND_INTERRUPTION]

Replacing a server for an image update ends connections for every app on it. A cache starts empty on every restart, even with a volume or after an administrator runs `SAVE`. It can change machine or engine. Apps must be able to refill it under load. A durable store reopens its volume. Changing its engine or machine requires a [move](backup-and-movement.md#06-moves).

Crashes can lose acknowledged `kv()` writes since the last disk sync, about a second or more on a slow disk. After a write or `EXEC`, run [`WAITAOF 1 0 <milliseconds>`](https://valkey.io/commands/waitaof/) on the same connection with a positive timeout. A local count of `1` confirms a sync of prior writes. A count of `0` leaves their durability unknown. A lost disk can take even synced writes. Keep markers for database transactions in the transaction they belong to.

`backup create` and scheduled captures include every prefix on a durable server. [Select an archive](backup-and-movement.md#03-failure_and_retention) and preview [recovery](backup-and-movement.md#05-recovery) with `zirbana backup restore production <instance> --database 0 --archive "$ARCHIVE"`. The preview compares the live key count with the count loaded from the archive using the destination image. Keys retain their expiration times, so counts can change before cutover.

Adding `--apply` restarts the server and replaces every prefix. Recovery requires the reviewed engine and data volume. The container can be a new one that mounts this volume. Clients reconnect with their current logins. The [Valkey library](../../crates/databases/valkey/README.md) can reconcile users and copy a live dataset without a project.

## [04]-[REMOVAL]

[Local sessions](development.md#02-what_stays) leave durable data and credentials with the checkout. If deployment state is lost, [recover access](backup-and-movement.md#051-databases) from the surviving server.

In a named environment, remove the request and apply the whole definition. An unused durable server stops and keeps its volume. After the app releases succeed, a shared server revokes the logins for the retired namespace, including replacements. Applying a selection leaves them in place. Restoring the request reopens its retained keys.

Removing an unused cache deletes its keys. On a shared cache, removing an app revokes its login and leaves its keys subject to expiration and eviction.

Preview deletion with `zirbana destroy production --delete app:shop/kv:cart`. Add `--apply` to erase the prefix. Deleting the last prefix on a retired server can remove its implicit volume. Delete a [declared volume](machines.md#051-volumes) separately.

## [05]-[NOT_BUILT]

- Deploying DigitalOcean Valkey needs matching eviction, sync and grants. The [library](../../crates/databases/managed-databases/README.md) orders it
- Promotion needs to stop the former writer and report possible loss when replica progress cannot account for acknowledged writes
- Online moves need to preserve expirations and pause writes at the switch. Cache replacement needs a plan for refill load
