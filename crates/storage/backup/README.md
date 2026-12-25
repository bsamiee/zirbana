# [ARCHIVE_REPOSITORY]

`zirbana-backup` keeps dated archives with application metadata in an S3-compatible bucket, Google Cloud Storage or Azure Blob Storage.

## [01]-[USE]

```rust
use std::num::NonZero;
use std::path::Path;
use std::sync::Arc;

use uuid::Uuid;
use zirbana_backup::{ArchiveFormat, Repository, RepositoryError, S3, Subject};
use zirbana_object_storage::ObjectStorage;

async fn save_orders(storage: ObjectStorage, id: Uuid, file: &Path) -> Result<(), RepositoryError> {
    let format = ArchiveFormat { content_type: "application/x-tar", metadata_name: "source" };
    let repository = Repository::<String>::new(Arc::new(S3 { storage, bucket: "backups".into() }), "production/".into(), format);
    let orders = Subject { service: "postgres".into(), name: "orders".into() };
    repository.save(&orders, id, &"primary".to_owned(), file, None).await?;
    repository.retain(&orders, NonZero::new(14).unwrap(), NonZero::<usize>::MIN).await
}
```

Keep the source file unchanged until `save` returns. `save` stores the SHA-256 of the file beside the metadata. After a lost reply it compares the size, digest and metadata of the stored archive with the request, without downloading it.

- `save` creates an archive only when its key is free. Repeating the same request returns the existing archive, and another content returns `Conflict`
- `save` takes the time until which the store must keep the archive. An archive already stored takes it too, and no save shortens a lock
- `open` downloads into a file open for reading and writing, returns the metadata and refuses content that differs from the digest
- `discard_unfinished` clears the parts of interrupted uploads selected by archive ID and start time
- `ArchiveFormat::metadata_name` holds letters, digits and underscores, as Azure accepts no other name
- `retain` keeps the newest complete archives for a subject, ordered by storage time and then archive ID

## [02]-[STORES]

`Repository` works over any `Store`. `S3` and `Objects` implement it.

| [INDEX] | [GUARANTEE]                 | [S3]                                | [OBJECTS]                                   |
| :-----: | :-------------------------- | :---------------------------------- | :------------------------------------------ |
|  [01]   | Stores                      | Buckets of `zirbana-object-storage` | Any `object_store`, such as Google or Azure |
|  [02]   | Concurrent saves of one ID  | Refused after the first             | Last one can replace the first              |
|  [03]   | Lock on a single archive    | Object Lock                         | Refused, set a retention policy instead     |
|  [04]   | Parts of interrupted upload | Removed by `discard_unfinished`     | Removed by expiry rules of the store        |

`Objects` looks for the key before it uploads, so give each archive an ID of its own. Azure drops unfinished parts after a week. Google Cloud Storage keeps them until a lifecycle rule with `AbortIncompleteMultipartUpload` removes them.
