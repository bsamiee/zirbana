# [ARCHIVE_REPOSITORY]

`zirbana-backup` keeps dated archives with application metadata in one bucket.

```rust
use std::num::NonZero;
use std::path::Path;

use uuid::Uuid;
use zirbana_backup::{ArchiveFormat, Repository, RepositoryError, Subject};
use zirbana_object_storage::ObjectStorage;

async fn save_orders(storage: ObjectStorage, id: Uuid, file: &Path) -> Result<(), RepositoryError> {
    let format = ArchiveFormat { content_type: "application/x-tar", metadata_name: "source" };
    let repository = Repository::<String>::new(storage, "backups".into(), "production/".into(), format);
    let orders = Subject { service: "postgres".into(), name: "orders".into() };
    repository.save(&orders, id, &"primary".to_owned(), file).await?;
    repository.retain(&orders, NonZero::new(14).unwrap(), NonZero::<usize>::MIN).await
}
```

- `save` creates the archive only when the key is free and reads back the size and metadata. Repeating the same request returns the existing archive
- `discard_unfinished` clears the parts of selected interrupted uploads
- `open` downloads into your file and returns the metadata
- `retain` keeps the newest complete archives for a subject, ordered by storage time and then archive ID
