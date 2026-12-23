# Files that survive a crash

`zirbana-filesystem` creates directories durably, replaces files atomically, holds advisory locks, installs verified downloads and keeps expiring caches on Linux and macOS.

```rust,no_run
use std::path::Path;

use zirbana_filesystem::locks::{Access, Lock};

fn publish(plan: &[u8]) -> std::io::Result<()> {
    let _held = Lock::acquire(Path::new("plans/release.lock"), Access::Exclusive)?;
    zirbana_filesystem::replace(Path::new("plans/release.json"), 0o600, plan)
}
```

`replace` accepts any reader, creates missing parent directories and installs the exact requested mode before committing. `replacement::stage` returns the open file for incremental writes. Dropping it before `commit` leaves the destination unchanged. Locks end with the value or the process holding them. An exclusive lock deletes its file when its value is dropped, and a waiter then locks a new one.

| [INDEX] | [FEATURE]   | [ADDS]                                                                                                                   |
| :-----: | :---------- | :----------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `downloads` | `Download` checks a SHA-256 while streaming, installs a file or unpacks a gzip tar, and skips a digest its receipt names |
|  [02]   | `cache`     | `Cache` runs one producer per key. `cache::prune` removes orphaned entries and entries past their age                    |
