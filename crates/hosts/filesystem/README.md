# [FILESYSTEM]

`zirbana-filesystem` replaces files so that a reader finds one whole version, also after a power loss. It holds locks between processes, installs verified downloads and keeps caches, on Linux and macOS.

```rust
use std::path::Path;

use zirbana_filesystem::locks::{Access, LockFile};

fn save(plan: &[u8]) -> std::io::Result<()> {
    let _lock = LockFile::new("plans/release.lock").lock(Access::Exclusive)?;
    zirbana_filesystem::replace(Path::new("plans/release.json"), Some(0o600), plan)
}
```

Other processes wait for the lock until `_lock` is dropped.

| [INDEX] | [FEATURE]   | [ADDS]                                                           |
| :-----: | :---------- | :--------------------------------------------------------------- |
|  [01]   | `tokio`     | `lock_async` and `entries`, on a Tokio runtime with time enabled |
|  [02]   | `digests`   | `digest`, the SHA-256 of a reader                                |
|  [03]   | `downloads` | `Download`, for programs and gzip tars                           |
|  [04]   | `cache`     | `Cache`, which keeps an entry while a folder needs it            |

None is on by default. The package needs nightly Rust.

## [01]-[ONE_FILE]

After a failed write, a kill or a power loss, the path of `replace` holds the old or the new version, never a part of one. The new version is on the disk once the call returns. A kill can leave a hidden `.tmp<random>` beside it, which nothing deletes.

- `replace` keeps the owner of the former file where the process may set it. `place` gives the file to the process or to the owner you name
- `None` in place of a mode keeps the mode of the former file. A new file then gets what the umask of the process leaves of 666
- Missing parent folders are created and survive a power loss too. `replacement::create_folder` creates one without a file
- Links at the path are replaced themselves, and their target stays
- ACLs and extended attributes are not copied

## [02]-[MORE_PATHS]

`replacement::place` takes a batch of files, links, copies and removals. It prepares all of them before it changes the first path, so a full disk, a missing right or an unknown owner changes nothing. It returns the paths that changed. A file or link that already has its content, mode and owner stays as it is.

Renames follow in the order of the batch, and they are not one step. After a kill, a power loss or a failed rename, the first paths can be new and the others old. Place the same batch again to complete it, unless a copy reads a path that the batch also changes.

After a failed rename, hidden `.<random>.<number>` entries keep the files and folders the batch had removed and the folders it had replaced. What it had only prepared is deleted. Kills and power losses can leave both.

- `Content::file` holds its bytes in memory as a secret, which no debug output shows. `Source::File` reads them from another file as it writes
- Sources that are no regular file, or change their length meanwhile, fail the batch
- `Content::File` takes an `Owner`, and the file has it before it appears at its path. `Owner` is parsed from `user` or `user:group`
- Digits alone are the number of an account. Anything else is its name
- Users without a group bring their login group. Numbers that no account has count as they are, with group 0
- Without an `Owner`, a file belongs to the process, with the group of any new file there. Another group alone is then no difference
- Copies keep the owner and mode of their source where the process may set them
- Copies share their content with the source through hard links where they can, and bring it to the disk first
- Change a file that shares its content with `replace`, as writing into it changes both
- Folders are exchanged in one step. Where a filesystem cannot, the old one is deleted first, and a kill then leaves the new one under its hidden name

`replacement::Batch` applies the rules on nested paths without changing a file, for programs that replace files on another computer.

`replacement::rename` moves a folder in one step that survives a power loss, also with contents you just wrote. It creates the folders above the new path, which has to be on the same filesystem.

- `Occupied::Refuse` answers `AlreadyExists` when something is at the path. An empty folder that appears there meanwhile can still be replaced
- `Occupied::Exchange` puts what was at the path where the new folder was, for you to delete
- Filesystems that cannot exchange folders return an error and change nothing

`Owner::give` sets the owner of a file or folder that exists. `Ownership::read` says whose one is, by name and number, and whether it belongs to the user you name. `Ownership::is` compares that with an `Owner`, and without one asks for that user. `entries` lists a folder with the metadata of each entry, and leaves out what is deleted meanwhile. A missing folder has none.

## [03]-[LOCKS]

`LockFile` names a file or folder, and a `Lock` is an exclusive or shared `flock` on it until the value is dropped. The programs `flock` on Linux and `lockf -k` on macOS take the same lock.

| [INDEX] | [OPERATION]  | [WHEN_THE_LOCK_IS_TAKEN]                                                   |
| :-----: | :----------- | :------------------------------------------------------------------------- |
|  [01]   | `lock`       | Blocks the thread without a limit, also when the same process has the lock |
|  [02]   | `lock_async` | Waits without a limit and without a thread. Drop its future to stop        |
|  [03]   | `try_lock`   | Answers `None` at once                                                     |
|  [04]   | `is_locked`  | Says whether somebody has it exclusively. Shared locks count as free       |

`LockFile::new` creates a missing file with its folders, except in `is_locked`. `LockFile::existing` creates nothing and answers `NotFound`, also when the file or folder is deleted while a caller waits. `existing` turns that error into `None`:

```rust
use zirbana_filesystem::existing;
use zirbana_filesystem::locks::{Access, Lock, LockFile};

async fn enter(attempt: &std::path::Path) -> std::io::Result<Option<Lock>> { existing(LockFile::existing(attempt).lock_async(Access::Exclusive).await) }
```

- Lock files stay. If you delete one without its lock, the next caller locks a new file beside a holder of the old one
- On NFS 4, a lock also keeps out other Linux machines that mount the export, unless they mount it with `local_lock`
- On a shared filesystem, never delete, rename or replace a lock file or a folder above it, also not while you hold the lock
- Another machine could then hold the same lock at once
- NFS 4 gives exclusive locks on files you may write alone. On a file you may only read there, `lock` returns an error
- On a folder of an NFS mount, `lock` succeeds and keeps out this machine alone. Lock a file to keep out others
- When a machine with a lock on NFS 4 is lost, others wait until its lease at the server ends, 90 seconds unless the server states another time
- Machines cut off for longer than that lease go on without their lock, and nobody tells them
- Older versions of NFS and other network filesystems can fail to keep out other computers without an error

## [04]-[DOWNLOADS]

`Download` names a URL and a SHA-256. Call `is_installed` with an `Artifact` to inspect the local installation without a network request. It reads the digest and mode of a standalone program or the receipt and executable of an archive.

`fetch` reads a file whose digest nobody knows yet, such as a list of checksums, with the same time limits and retries.

`DownloadError::kind` says in the words of `std::io::ErrorKind` what a failure asks of you. `HostUnreachable`, `ResourceBusy` and `TimedOut` can succeed later, and `install`, `read` and `fetch` repeat them before they fail. `InvalidData` means that the URL has another file than its digest says.

`install` skips a current installation and verifies a new download before replacing the destination. After an interruption, call it again. It can publish a staged archive when its receipt matches the requested digest and it contains the executable.

- `Artifact::Executable` is one file with mode 755
- `Artifact::Archive` owns its folder. Keep settings and data elsewhere, because a successful directory exchange replaces the entire folder
- Filesystems without directory exchange leave the installed release in place and return a replacement error
- Files you change inside such a folder are not noticed, and `install` leaves them

## [05]-[CACHE]

`Cache::new` takes the folder of the entries and a folder that needs them, such as a checkout. `get_or_insert` returns the entry of a key or runs the function that produces it.

Each folder keeps the entry it read last for each purpose. `retain` releases that folder’s references for purposes you omit, so keep each kind of entry in a folder of its own. `Cache::prune` deletes entries that no existing folder keeps.

`Cache` needs a filesystem with hard links. Entries have mode 644, so keep no secrets in them. One process computes an entry while others wait for it, also on other machines that share the folder over NFS 4. When it fails or is killed, one of those that wait goes on. Machines on NFS can compute an entry twice only while `prune` runs, and the later result stays.
