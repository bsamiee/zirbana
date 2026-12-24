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
    repository.save(&orders, id, &"primary".to_owned(), file, None).await?;
    repository.retain(&orders, NonZero::new(14).unwrap(), NonZero::<usize>::MIN).await
}
```

Keep the source file unchanged until `save` returns. `save` stores the SHA-256 of the file beside the metadata. After a lost reply it compares the size, digest and metadata of the stored archive with the request, without downloading it.

- `save` creates an archive only when its key is free. Repeating the same request returns the existing archive, and another content returns `Conflict`
- `save` takes the time until which the store must keep the archive. The bucket needs Object Lock
- `open` downloads into a file open for reading and writing, returns the metadata and refuses content that differs from the digest
- `discard_unfinished` clears the parts of interrupted uploads selected by archive ID and start time
- `retain` keeps the newest complete archives for a subject, ordered by storage time and then archive ID
