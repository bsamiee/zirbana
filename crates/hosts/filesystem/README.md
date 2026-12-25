# [FILESYSTEM]

`zirbana-filesystem` creates directories durably, replaces files atomically, holds advisory locks, installs verified downloads and keeps caches on Linux and macOS.

```rust,no_run
use std::path::Path;

use zirbana_filesystem::locks::{Access, Lock};

fn publish(plan: &[u8]) -> std::io::Result<()> {
    let _held = Lock::acquire(Path::new("plans/release.lock"), Access::Exclusive)?;
    zirbana_filesystem::replace(Path::new("plans/release.json"), 0o600, plan)
}
```

`replace` accepts any reader, creates missing parent directories and installs the exact requested mode before committing. `replacement::create` does the same and gives the file to its caller, whoever owned the former one. `replacement::link`, `copy` and `remove` point a name at a target, put a file or folder at a second path and take one away, each synced to disk. `replacement::stage` returns the open file for incremental writes. Dropping it before `commit` leaves the destination unchanged. Locks end with the value or the process holding them. The lock file stays in place so waiters and other processes lock the same file.

`Cache::new` takes the folder of the entries and the folder that needs them, such as a checkout. Each purpose of that folder keeps the entry it read last as a hard link. `Cache::prune` removes the entries no existing folder keeps. The lock file of a key goes once its entry is stored, since each waiter reads the entry again.

| [INDEX] | [FEATURE]   | [ADDS]                                                                                                               |
| :-----: | :---------- | :------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `downloads` | `Download` verifies a SHA-256 while streaming and installs a file or replaces the whole directory of a gzip tar      |
|  [02]   | `cache`     | `Cache` runs one producer per key and keeps what a folder needs. `cache::prune` classifies the entries of any folder |

Archives own their installation directories. Each receipt is published with its archive contents. Keep configuration and runtime data outside that directory.
