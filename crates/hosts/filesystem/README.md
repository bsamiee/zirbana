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

Other processes wait for the lock until `_held` is dropped.

| [INDEX] | [FEATURE]     | [ADDS]                                                      |
| :-----: | :------------ | :---------------------------------------------------------- |
|  [01]   | `async-locks` | `Lock::acquire_async`, on a Tokio runtime with time enabled |
|  [02]   | `digests`     | `digest`, the SHA-256 of a reader                           |
|  [03]   | `downloads`   | `Download`, for programs and gzip tars. Needs nightly Rust  |
|  [04]   | `cache`       | `Cache`, which keeps an entry while a folder needs it       |

None is on by default.

## [01]-[ONE_FILE]

After a failed write, a kill or a power loss, the path of `replace` holds the old or the new version, never a part of one. The new version is on the disk once the call returns. A kill can leave a hidden `.tmp<random>` beside it, which nothing deletes.

- `replace` keeps the owner of the former file where the process may set it. `replacement::create` gives the file to the process
- `replacement::stage` returns an open file to write in steps. On a Mac, a power loss shortly after `commit` can bring the old version back
- Missing parent folders are created and survive a power loss too. `replacement::create_folder` creates one without a file
- Links at the path are replaced themselves, and their target stays
- ACLs and extended attributes are not copied

## [02]-[MORE_PATHS]

`replacement::place` takes a batch of files, links, copies and removals. It prepares all of them before it changes the first path, so a full disk or a missing right changes nothing.

Renames follow in the order of the batch, and they are not one step. After a kill, a power loss or a failed rename, the first paths can be new and the others old. Hidden `.<random>.<number>` entries beside them keep what the batch had prepared or moved. Place the same batch again to complete it, unless a copy reads a path that the batch also changes.

- Copies share their content with the source through hard links where they can. Change such a file with `replace`, as writing into it changes both
- Folders are exchanged in one step. Where a filesystem cannot, the old one is deleted first, and a kill then leaves the new one under its hidden name

## [03]-[LOCKS]

`Lock` holds an exclusive or a shared `flock` until the value is dropped. The programs `flock` on Linux and `lockf -k` on macOS take the same lock.

- `acquire` waits without a limit, also when the same process holds the lock already. Drop the future of `acquire_async` to stop waiting
- Lock files stay. If you delete one, the next caller locks a new file beside a holder of the old one
- Keep them on a local disk. On a network filesystem, `flock` can fail to keep out other computers without an error

## [04]-[DOWNLOADS]

`Download` names a URL and a SHA-256. Call `is_installed` with an `Artifact` to inspect the local installation without a network request. It reads the digest and mode of a standalone program or the receipt and executable of an archive.

`install` skips a current installation and verifies a new download before replacing the destination. After an interruption, call it again. It can publish a staged archive when its receipt matches the requested digest and it contains the executable.

- `Artifact::Executable` is one file with mode 755
- `Artifact::Archive` owns its folder. Keep settings and data elsewhere, because a successful directory exchange replaces the entire folder
- Filesystems without directory exchange leave the installed release in place and return a replacement error
- Files you change inside such a folder are not noticed, and `install` leaves them

## [05]-[CACHE]

`Cache::new` takes the folder of the entries and a folder that needs them, such as a checkout. `get_or_insert` returns the entry of a key or runs the function that produces it.

Each folder keeps the entry it read last for each purpose. `retain` releases that folder’s references for purposes you omit. `Cache::prune` deletes entries that no existing folder keeps.

`Cache` needs a filesystem with hard links. Entries have mode 644, so keep no secrets in them.
