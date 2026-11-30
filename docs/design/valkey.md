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
- Kept requests sharing one server refuse each other's writes once one fills its memory
- Valkey serves no stream: a stream is a log on PostgreSQL, and job state is the queue's
- Valkey Search grows the image from 199 to 524 MB and runs no forkless save, so search stays PostgreSQL's

## [02]-[SERVER]

Valkey runs its official image by digest, configured by command arguments, variables, files on its volume, and `CONFIG SET` alone, with no image of this repository: the image takes its whole configuration that way, and an image per member adds a build and a registry for no setting.

- Command is `valkey-server --aclfile /data/users.acl --dir /data`, then the settings of its category, on port 6379 with its volume at `/data`
- Engine uploads `/data/users.acl`, owned by uid and gid 999, at each create of the container, holding the default user alone
- Default user's line is `user default on #<sha256 of a generated password> ~* &* +@all`, ended by a newline
- `nopass` default users serve any client, so the generated password guards the server from its first start
- Container variable `VALKEYCLI_AUTH` holds that password, and readiness is `{ exec: ['valkey-cli', '-e', 'ping'] }`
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
- Quarter above `maxmemory` holds client buffers, fragmentation, and the copy-on-write of the fork each append-only rewrite takes
- Valkey 9.2 forks every append-only rewrite, and its forkless save covers RDB alone
- `maxclients` stays Valkey's 10000, which Valkey raises its own file limit to hold
- With no limit the kernel kills a key-value server and the append-only file loses its last second, and a fixed `maxmemory` ignores the machine
- Settings Valkey takes by `CONFIG SET` change at the apply, `maxmemory` among them, and a setting it fixes at start recreates inside the window
- Valkey states its telemetry as an ACL user allowed `info` alone, read by the Collector's `redis` receiver

## [03]-[SHARES]

Each share of either category is an ACL user named by its spelling `n`, with key prefix `n:`, and its rules are `on #<sha256 of its password> ~n:* &n:* +@all -@admin -@dangerous +info`, saved by `ACL SAVE`. Its module connects at the instance's loopback port as `default`, a port that refuses or answers nothing failing apart from a refused login, and reads each user by `ACL GETUSER` into a typed observed record: a user is current where it holds exactly its stated rules, off where it is `off`, and stale otherwise. A wanted user not current is set by `ACL SETUSER <user> reset` followed by its rules, a user no request wants is set `off`, and every apply of the instance's shares ends with `ACL SAVE`, one with no change included.

- Separator `:` keeps `~n:*` from matching another share whose spelling begins with `n`
- `+@all` less admin and dangerous commands serves transactions and scripts, which a list of `+@read +@write` fails
- GLIDE, the Valkey organization's client, runs `INFO REPLICATION` as it connects and refuses to connect without `INFO`, which `-@dangerous` removes
- `ioredis` and `iovalkey` warn on every connect without `INFO` that their ready check failed
- `INFO` shows a share user the server's version, clients, memory, persistence, replication role, and command and error counts
- `INFO` also shows each database's count of keys, and no key name, value, or credential
- Shares publish and subscribe on channels under their prefix, as `&n:*` grants, which the generated doc comment of `cache` states
- In Valkey 9.2.0 `#` adds a password beside those a user holds and `reset` alone flushes them, so a user set again keeps no old password
- `ACL SETUSER` alone is lost when Docker's restart policy restarts the server, and a plan reads users from memory and plans no save
- Save that failed is made by the next `up` with nothing to change, since every apply of the shares ends with one
- Member module writes no share user: `shares` writes each one after the server's gate
- Recreates upload the ACL file over the saved one, and the share procedure then makes each user again from the unit's record
- Each call is bounded by 30 seconds, a timeout failing as stalled and a refusal as refused, both naming the whole command (`ACL SETUSER`) and its user

## [04]-[FORMS]

| [INDEX] | [FORM]          | [CACHE]                                       | [KEY_VALUE]                                    |
| :-----: | :-------------- | :-------------------------------------------- | :--------------------------------------------- |
|  [01]   | `machine`       | Container of the image, no volume kept        | Container of the image, one volume per request |
|  [02]   | `cluster`       | StatefulSet of the image                      | StatefulSet of the image, one volume claim     |
|  [03]   | `aiven.cache()` | Aiven for Valkey service, its users per share | Refused by name                                |

`aiven.cache()`:
- Aiven for Valkey under `valkey_maxmemory_policy` `allkeys-lru` and `valkey_persistence` `off`
- Each share is a service user through Aiven's API, its password read back under `include_secrets`, so no credential is returned once alone
- Its service is named `<backend>-<environment>-<instance>` in its project, its mark the service's tags
- Aiven's maintenance window takes the environment's window weekday of fewest writes, at the window's start
- `kv()` takes no hosted form: a hosted form named for it is refused at planning by name, with the vendor facts that refuse it
- Aiven for Valkey's `valkey_persistence` takes `off` or `rdb` and no append-only file, so kept keys there lose every write since the last snapshot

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
- Raised `major` values recreate the server from the new major's image over the same volume inside the window, after its newest backup
- Valkey 9.0 and 9.1 write RDB version 80 under header `VALKEY080`, where 7.2 and 8 wrote 11 under `REDIS0011`
