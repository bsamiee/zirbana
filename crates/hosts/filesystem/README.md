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

`replace` accepts any reader, creates missing parent directories and installs the exact requested mode before committing. `replacement::create` does the same and gives the file to its caller, whoever owned the former one. `replacement::stage` returns the open file for incremental writes. Dropping it before `commit` leaves the destination unchanged.

`replacement::place` takes a batch of files, links, copies and removals. It stages all of them beside their destinations before it commits the first, so a full disk or a missing right leaves every path as it was. A rename that fails leaves the earlier paths placed. Copies read what was there before the batch, and nothing is written or removed through a link the batch places.

Locks end with the value or the process holding them. The lock file stays in place so waiters and other processes lock the same file. A caller that removes one, as a cache does, holds it while it does, and `acquire_async` then locks the new file.

`Cache::new` takes the folder of the entries and the folder that needs them, such as a checkout. Each purpose of that folder keeps the entry it read last. `Cache::prune` removes the entries no existing folder keeps. A key and a purpose are any text. Beside its folder a cache holds `.links`, `.locks` and `.lock`.

| [INDEX] | [FEATURE]   | [ADDS]                                                                                                               |
| :-----: | :---------- | :------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `downloads` | `Download` verifies a SHA-256 while streaming and installs a file or replaces the whole directory of a gzip tar      |
|  [02]   | `cache`     | `Cache` runs one producer per key and keeps what a folder needs.                                                      |

A download ends after 15 seconds without a connection or 30 without a byte, and starts again up to three times. Archives own their installation directories, with `<folder>.lock` and `<folder>.staged` beside them. Each receipt is published with its archive contents. Keep configuration and runtime data outside that directory.
