# Archive repository

`zirbana-backup` keeps dated archives of anything in one bucket. Your metadata travels with each archive, and an archive counts only when its size and metadata read back as written.

```rust
use std::num::NonZero;
use std::path::Path;

use uuid::Uuid;
use zirbana_backup::{ArchiveFormat, Repository, RepositoryError, Subject};
use zirbana_object_storage::ObjectStorage;

async fn save_orders(storage: ObjectStorage, id: Uuid, file: &Path, bytes: u64) -> Result<(), RepositoryError> {
    let format = ArchiveFormat { content_type: "application/x-tar", metadata_name: "source" };
    let repository = Repository::<String>::new(storage, "backups".into(), "production/".into(), format);
    let orders = Subject { service: "postgres".into(), name: "orders".into() };
    let archive = repository.save(&orders, id, &"primary".to_owned(), file, bytes).await?;
    repository.retain(&archive, NonZero::new(14).unwrap(), NonZero::<usize>::MIN).await
}
```

- `save` never replaces an archive, and a repeated call with one `id` finds the first upload
- `discard_unfinished` clears the parts of an interrupted upload before a retry
- `open` downloads into your file and returns the metadata
- `retain` counts complete archives alone, so a broken one never pushes out a good one
