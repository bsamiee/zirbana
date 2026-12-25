# [CACHES_AND_KEY_VALUE]

`cache()` gives an app keys that the server can drop at any time. `kv()` gives it keys that stay until they are deleted or expire. Both use the Redis protocol and run on your machines, on Valkey or, with `selfHosted: ['redis']`, on Redis. No hosted supplier serves them.

## [01]-[CONNECTION]

Logins of an app reach no key or channel outside its [prefix](../SHAPE.md#03-app_access). Commands that read or write without naming a key, such as `SCAN`, `KEYS` and `FLUSHALL`, fail with `NOPERM`.

Apps that an [`instance`](../SHAPE.md#012-environments) puts on one server share its memory, so one app can push out the cached keys of another, or fill the store both write to. A cache and a key-value store never share a server, as eviction and persistence apply to all of it.

## [02]-[LIMITS]

| [INDEX] | [BEHAVIOR]     | [CACHE]                                         | [KEY_VALUE]                                        |
| :-----: | :------------- | :---------------------------------------------- | :------------------------------------------------- |
|  [01]   | Memory limit   | 512 MiB                                         | 1 GiB                                              |
|  [02]   | Server is full | Drops least recently used keys, expiring or not | Refuses writes with `OOM`, still reads and deletes |
|  [03]   | Kept on disk   | Logins alone                                    | Every write, flushed once a second                 |

Memory limits apply to a server and not to each app. They come with the engine release, and no definition can state others. Give keys of a `kv()` an expiry or delete old ones, and compare its memory with `maxmemory` in `zirbana metrics production`.

## [03]-[LOSS_AND_INTERRUPTION]

Caches are empty after a crash and after a restart of Docker or the machine. Your app has to work with an empty one, and its database has to bear the load that then arrives.

From a `kv()`, a crash can take the last second of writes although the app got its replies, and more on a slow disk. Locks and markers for finished work can vanish that way. Where that matters, send `WAITAOF 1 0 <milliseconds>` after the write, which answers `1` first once the write is on disk. Or keep the marker in PostgreSQL, in the transaction it belongs to.

- New engine releases can bring another server version. `apply` then replaces the server, which ends connections and empties a cache
- Recorded servers cannot change between Valkey and Redis, or [move](backup-and-movement.md#06-moves) to another machine. `plan` refuses both

Both refusals cover caches too, because their logins lie on a volume. Give the cache another key in the definition, without `aliases`. It then gets a server of its own on the engine and machine you want, and starts empty. `zirbana destroy production --apply --delete app:shop/cache:sessions` removes what is left of the former one.

## [04]-[REMOVAL]

Once a declaration is gone, the next `apply` stops a server that nobody else uses and keeps its volume. Declare a `kv()` again, and it has its keys. On a shared server, the login goes and the keys stay, in a cache until they are evicted. `destroy --delete` with the address of the request deletes them.

Copy a store before you delete it. The [Valkey package](../../crates/databases/valkey/README.md#03-copies) reads all keys of a live server into one file and starts a new server from it. A deployment does neither.

## [05]-[NOT_BUILT]

- Failover stops the old writer first. It promotes a replica that holds the acknowledged writes, which its presence alone does not prove
- Caches start empty after a move, unless the team asks for their content. The plan names the load that follows
