# [BACKUP]

`zirbana-backup` keeps dated copies of a file, such as database dumps, in an S3-compatible bucket, Google Cloud Storage or Azure Blob Storage. It finds the newest copy, proves that its content is what you saved, and deletes those of a schedule by age.

It makes no dump and starts nothing by itself. For PostgreSQL, [`Server::dump`](../../databases/postgres/README.md#02-recovery) makes the file. Backups of a Zirbana deployment are in the [design](../../../docs/design/backup-and-movement.md).

## [01]-[ARCHIVE_A_DUMP]

```toml
[dependencies]
jiff = "1"
uuid = "1"
zirbana-backup = "0.0.0"
zirbana-object-storage = "0.0.0"
```

The package needs the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml). This function archives a dump, reads it back, and then deletes scheduled archives older than 30 days.

```rust
use std::fs::File;
use std::num::NonZero;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use uuid::Uuid;
use zirbana_backup::{ArchiveFormat, Capture, Repository, RepositoryError, S3, Subject};
use zirbana_object_storage::ObjectStorage;

async fn archive_orders(storage: ObjectStorage, id: Uuid, captured: Timestamp, dump: &Path, copy: &Path) -> Result<(), RepositoryError> {
    let format = ArchiveFormat { content_type: "application/x-tar", metadata_name: "source" };
    let repository = Repository::new(Arc::new(S3 { storage, bucket: "backups".into() }), "production/".into(), format);
    let orders = Subject { service: "postgres".into(), name: "orders".into() };
    let parallel = NonZero::new(8).unwrap();

    repository.discard_unfinished(&orders, |unfinished, _| unfinished == id, parallel).await?;
    let saved = repository.save(Capture { subject: &orders, id, captured, is_scheduled: true, description: "primary", file: dump, retain_until: None }).await?;
    repository.open(&saved, File::options().read(true).write(true).create(true).truncate(true).open(copy)?).await?;
    repository.retain(&saved, Duration::from_hours(30 * 24), parallel).await?;
    Ok(())
}
```

Choose a new `id` for each capture and store it with `captured` before the first call. After an interruption, run the function again with the same values. A new ID could store the same capture twice.

- Do not change the file until `save` returns
- State `is_scheduled: false` for an archive somebody asked for, and `retain` never deletes it
- `description` takes any serializable value. Amazon S3 allows 2 KB for it
- `save` never replaces an archive. If the ID holds another capture, it fails with `Conflict`
- Keep one `ArchiveFormat` for the life of a prefix. With another one, the package can no longer read the former archives

## [02]-[READING]

`list` returns the archives of a subject, newest first, and beside them those it cannot read as `Unread`. Its `defect` tells why:
- `Field`: metadata is missing or damaged, for example after somebody copied the archive without it
- `Undescribed`: the store refused to describe the archive, with its error in `refusal`. Content can be whole, so look at the rights of the login

`find` and `latest` fail with `Unread` for such an archive, `latest` while it can be the newest one. When the store gives no answer, fails itself or asks for fewer requests, all three fail with its error, as nothing is known of the archive then.

`open` writes an archive into a file and compares its digest. Use the file only after `Ok`. After an error it can hold partial or wrong content.

`save` reads nothing back, so call `open` for each archive you count on, as the example does. It proves that the content is what you saved, and not that it restores. Test that yourself, for PostgreSQL with [`rehearse`](../../databases/postgres/README.md#02-recovery).

## [03]-[DELETION]

`retain` takes the archive you just saved and deletes the scheduled archives of its subject that were captured more than `keep` before it. The saved one always stays, so nothing is deleted while saving fails, however old the last archive is. It does not read content, so if your dumps are broken for longer than you keep them, it deletes the last good one.

- Archives saved with `is_scheduled: false` stay until you `remove` them
- Archives under a hold stay, and later runs delete them once the hold has ended
- Age ends at the capture of the saved archive, or when the store received it if that is earlier, so a clock that runs ahead deletes nothing early
- Unreadable archives stay. `remove` deletes one by its ID. Pass the `version` you read, so that no newer object goes in its place
- `Undescribed` archives have no `version`, so in a bucket with versions `remove` hides them and keeps their content
- `retain` returns what it deleted and beside it the unreadable archives. After a failure, `Unremoved` holds both and what is left

Whoever has a login that deletes archives can delete them all, and one who can write can replace content and digest. Set `retain_until` or a retention policy on the bucket against that. Repeating `save` can extend `retain_until` and never shorten it.

`discard_unfinished` deletes the parts that a killed `save` left on S3, which cost money. Select them by ID or age, as it also ends a `save` that still runs.

## [04]-[STORES]

`S3` takes a bucket of [`zirbana-object-storage`](../object-storage/README.md), and `Objects` any `object_store` client.

| [INDEX] | [SUBJECT]                      | [S3]                                        | [OBJECTS]                                     |
| :-----: | :----------------------------- | :------------------------------------------ | :-------------------------------------------- |
|  [01]   | `retain_until`                 | Needs Object Lock, which R2 and Spaces lack | Refused, set a retention policy on the bucket |
|  [02]   | Parts of a killed `save`       | Deleted by `discard_unfinished`             | Azure deletes them after a week, Google never |
|  [03]   | Deletion in a versioned bucket | Final                                       | Old version stays by rules of the bucket      |

- On B2, and over 16 MiB on Google, simultaneous calls of `save` with one ID all succeed, and the last archive hides or replaces the others
- On Google, add a lifecycle rule with `AbortIncompleteMultipartUpload`, or the parts cost money for good
- `object_store` ends a request after 30 seconds. For large archives on a slow line, raise `ClientOptions::with_timeout`

A login that can only create objects is enough for `save`, so a server cannot delete its own backups. B2, and files over 16 MiB on Google and Azure, need the right to read as well. The other calls need these rights on S3:
- `list` and `open`: `s3:ListBucket` and `s3:GetObject`, and to see holds `s3:GetObjectRetention` and `s3:GetObjectLegalHold`
- `retain` and `remove`: `s3:DeleteObject`, or `s3:DeleteObjectVersion` in a bucket with versions
- `discard_unfinished`: `s3:ListBucketMultipartUploads`, `s3:ListMultipartUploadParts` and `s3:AbortMultipartUpload`
