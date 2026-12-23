# Durable file writes

`zirbana-filesystem` publishes individual files on Linux and macOS. It creates missing parent directories and syncs the directories that gained entries.

```rust
use std::path::Path;

zirbana_filesystem::replace(Path::new("plans/release.json"), 0o600, contents.as_slice())?;
```

`replace` accepts any reader and installs the exact requested mode before committing the file. Use `stage` to write incrementally or finish other work before publication. The returned `AtomicWriteFile` uses the requested creation mode subject to the process umask. Call its `commit` method to publish the staged contents. Dropping it before that leaves the destination unchanged.

Use `create_dir_all` on its own when a directory will hold several files or an extracted archive. All three operations use blocking filesystem calls.
