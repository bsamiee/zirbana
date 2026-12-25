# [FILESYSTEM]

`zirbana-filesystem` replaces files so that a reader finds one whole version, also after a power loss. It holds locks between processes, installs verified downloads and keeps caches, on Linux and macOS.

```rust
use std::path::Path;

use zirbana_filesystem::locks::{Access, Lock};

fn publish(plan: &[u8]) -> std::io::Result<()> {
    let _held = Lock::acquire(Path::new("plans/release.lock"), Access::Exclusive)?;
    zirbana_filesystem::replace(Path::new("plans/release.json"), 0o600, plan)
}
```

Both calls create the missing folder `plans`. The lock keeps other processes out until `_held` is dropped.

| [INDEX] | [FEATURE]     | [ADDS]                                                      |
| :-----: | :------------ | :---------------------------------------------------------- |
|  [01]   | `async-locks` | `Lock::acquire_async`, on a Tokio runtime with time enabled |
|  [02]   | `digests`     | `digest`, the SHA-256 of a reader                           |
|  [03]   | `downloads`   | `Download`, for programs and gzip tars. Needs nightly Rust  |
|  [04]   | `cache`       | `Cache`, which keeps an entry while a folder needs it       |

None is on by default.

## [01]-[ONE_FILE]

`replace` writes to a hidden file beside the destination, sets the mode, syncs the file, renames it and syncs the folder. Failed writes leave the old version in place. After a kill or a power loss the path holds the old or the new version, never a part of one. A hidden `.<file>.<random>` can stay beside it, and nothing deletes that file.

On Linux the new version is on the disk once the call returns. On a Mac, a power loss shortly after can bring the old version back, as `replace` does not flush the cache of the disk after the rename. `place` does.

- `replace` keeps the owner of the former file where the process may set it. `replacement::create` gives the file to the process
- `replacement::stage` returns the open file, to write in steps. Its mode is reduced by the umask. Dropped before `commit`, it changes nothing
- Links at the path are replaced themselves, and their target stays
- Hard links to the former file keep the old content. ACLs and extended attributes are not copied

## [02]-[MORE_PATHS]

`replacement::place` takes a batch of files, links, copies and removals. It prepares all of them beside their destinations before it renames the first, so a full disk, a missing right or a file stated where a folder stands changes nothing. Copies read what was there before the batch.

Renames follow in the order of the batch. After a kill, a power loss or a failed rename among them, the first paths are new and the others old, and hidden `.<random>.<number>` entries can stay. Place the same batch again to complete it, unless a copy reads a path that the batch also changes.

- Copies share their content with the source through hard links where they can. Change such a file with `replace`, as writing into it changes both
- Folders are exchanged in one step. Where a filesystem cannot, the old one is deleted first, and a kill then leaves the new one under its hidden name

`replacement::publish` syncs a prepared `TempDir` and gives it its name. `Taken::Keep` discards it when a folder with content has the name. `Taken::Exchange` replaces that folder and deletes it. Create the `TempDir` on the filesystem of the destination. From another one, `Taken::Exchange` fails after it deleted the old folder, and the prepared folder is deleted too.

## [03]-[LOCKS]

`Lock` holds an exclusive or a shared `flock`. It ends when the value is dropped or the process dies, so no lock is left after a crash. The programs `flock` on Linux and `lockf -k` on macOS take the same lock.

- `acquire` waits without a limit, also when the same process holds the lock already
- `acquire_async` leaves the blocking threads free while it waits. Drop the future to stop. Waiters are not served in order
- `try_acquire` returns `None` when the lock is taken
- Lock files stay. If you delete one, the next caller locks a new file beside a holder of the old one

Keep lock files on a local disk. On a network filesystem, `flock` keeps out other computers only where that filesystem supports it. The library does not detect this, and no test covers it.

## [04]-[DOWNLOADS]

`Download` names a URL and a SHA-256. `install` leaves a current installation alone without a request. Otherwise it checks the digest before it changes the destination, so an earlier version keeps working until the new one has arrived whole. `read` returns the bytes.

| [INDEX] | [ARTIFACT]             | [CURRENT_WHEN]                                                   | [REPLACES]           |
| :-----: | :--------------------- | :--------------------------------------------------------------- | :------------------- |
|  [01]   | `Artifact::Executable` | Content has the digest and mode is 755                           | One file             |
|  [02]   | `Artifact::Archive`    | File `.sha256` in the folder matches and the program can execute | Folder with contents |

Archives own their folder. Another release deletes everything else in it, so keep settings and data elsewhere. Files changed by hand inside are not noticed. Archives without the stated program are refused, and the old folder stays.

Requests end after 15 seconds without a connection or 30 seconds without a byte. Lost connections and the answers 408, 429 and 5xx are retried 3 times, each time from the first byte. After a kill, call `install` again. It deletes the unfinished `<folder>.staged`. Processes that install the same archive wait for one another at `<folder>.lock`.

## [05]-[CACHE]

`Cache::new` takes the folder of the entries and a folder that needs them, such as a checkout. `get_or_insert` returns the entry of a key or runs the function that produces it. Callers of one key, also in other processes, wait for one production. When it fails, nothing is stored.

Entries have no age and no size limit. Each folder keeps the entry it read last for each purpose, and `retain` gives up the purposes it does not list. Call `Cache::prune` to delete the entries that no existing folder keeps.

`Cache` needs a filesystem with hard links and creates `<folder>.links`, `<folder>.locks` and `<folder>.lock` beside its folder. Entries have mode 644, so keep no secrets in them.
