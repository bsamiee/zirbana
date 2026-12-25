# [ARCHIVE_REPOSITORY]

`zirbana-backup` keeps dated archives with a description of their data in an S3-compatible bucket, Google Cloud Storage or Azure Blob Storage.

## [01]-[USE]

```rust
use std::num::NonZero;
use std::path::Path;
use std::sync::Arc;

use jiff::Timestamp;
use uuid::Uuid;
use zirbana_backup::{ArchiveFormat, Capture, Repository, RepositoryError, S3, Subject};
use zirbana_object_storage::ObjectStorage;

async fn save_orders(storage: ObjectStorage, id: Uuid, captured: Timestamp, file: &Path) -> Result<(), RepositoryError> {
    let format = ArchiveFormat { content_type: "application/x-tar", metadata_name: "source" };
    let repository = Repository::new(Arc::new(S3 { storage, bucket: "backups".into() }), "production/".into(), format);
    let orders = Subject { service: "postgres".into(), name: "orders".into() };
    repository.save(Capture { subject: &orders, id, captured, description: "primary", file, retain_until: None }).await?;
    repository.retain(&orders, NonZero::new(14).unwrap(), NonZero::new(8).unwrap()).await.map(drop)
}
```

Keep the source file unchanged until `save` returns. An archive holds the SHA-256 of its file, the moment its data was captured and a description of any serializable type.

- `save` creates an archive when its key is free, with a login that may only create
- B2 needs the right to read as well, and so do Google and Azure for files over 16 MiB
- When the key is held or the reply was lost, the stored size, digest, capture time and description decide
- Repeating the same request returns the existing archive, and another content returns `Conflict`
- `retain_until` asks the store to keep the archive until then. A repeated `save` extends an earlier end and never shortens one
- `list` returns archives with the newest capture first and reads each one. A backup that started earlier and finished later does not count as newest
- Beside them it returns `Unread`, the archives it cannot read, each with its ID, size and the field that is missing or in another form
- `latest` answers the first archive of `list` and stops reading once every archive left was saved before that capture
- `latest` fails with `Unread` while an archive it cannot read can be newer than its answer. Choose one from `list`, or save another first
- When the clock of a database ran ahead of the store, `latest` can differ from `list`. Its answer is never older than the archive saved last
- `open` replaces the contents of a file open for reading and writing. `Damaged` says that they differ from the saved digest, so open the next archive
- `read_description` decodes the description into a type of the caller and names the archive and field that differ
- No other operation decodes it, so an archive whose description has the shape of another program version is still listed, counted and removed
- `retain` removes all but the newest archives of a subject. A held archive stays until a later run after its hold ends
- `remove` deletes the archives a caller names, in the version that was listed, such as those of a customer who leaves
- Both return what they removed. `Unremoved` holds that as well, and each archive that is left with its cause
- `retain` neither counts nor removes an unread archive, and every run names it in `Unremoved`. `Store::remove` deletes it by its `key` and version
- `discard_unfinished` clears the parts of interrupted uploads, selected by archive ID and the moment the last part arrived
- `ArchiveFormat::metadata_name` holds letters, digits and underscores, as Azure accepts no other name

## [02]-[STORES]

`Repository` works over any `Store`. `S3` and `Objects` implement it.

| [INDEX] | [GUARANTEE]                 | [S3]                                | [OBJECTS]                                   |
| :-----: | :-------------------------- | :---------------------------------- | :------------------------------------------ |
|  [01]   | Stores                      | Buckets of `zirbana-object-storage` | Any `object_store`, such as Google or Azure |
|  [02]   | Concurrent saves of one ID  | One is stored, except on B2         | One is stored, except large files on Google |
|  [03]   | Lock on a single archive    | Object Lock                         | Refused, set a retention policy instead     |
|  [04]   | Parts of interrupted upload | Removed by `discard_unfinished`     | Removed by expiry rules of the store        |

- Give each archive an ID of its own. B2 judges no conditional write, and Google Cloud Storage none for files over 16 MiB
- Saves of one ID that end at the same moment can both be stored there
- `retain` leaves an archive that a retention policy of a Google or Azure bucket keeps. `Objects` tells it by the text of the refusal
- Azure drops unfinished parts after a week. Google Cloud Storage keeps them until a lifecycle rule with `AbortIncompleteMultipartUpload` removes them
