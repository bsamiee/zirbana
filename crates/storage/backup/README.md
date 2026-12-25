# [ARCHIVE_REPOSITORY]

`zirbana-backup` keeps dated copies of a file, such as database dumps, in an S3-compatible bucket, Google Cloud Storage or Azure Blob Storage. It finds the newest one, compares its content with the saved digest and deletes old ones. You make the file yourself, for example with [`Server::dump`](../../databases/postgres/README.md#02-recovery) for PostgreSQL. Backups of a Zirbana deployment are in the [design](../../../docs/design/backup-and-movement.md).

## [01]-[USE]

```toml
[dependencies]
jiff = "1"
uuid = "1"
zirbana-backup = "0.0.0"
zirbana-object-storage = "0.0.0"
```

Archive a dump, read it back, and then keep the newest 14.

```rust
use std::fs::File;
use std::num::NonZero;
use std::path::Path;
use std::sync::Arc;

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
    let saved = repository.save(Capture { subject: &orders, id, captured, description: "primary", file: dump, retain_until: None }).await?;
    repository.open(&saved, File::options().read(true).write(true).create(true).truncate(true).open(copy)?).await?;
    repository.retain(&orders, NonZero::new(14).unwrap(), parallel).await?;
    Ok(())
}
```

Choose a new `id` for each capture and store it before the first call. After an interruption, run the function again with the same values.

## [02]-[ARCHIVES]

Each archive is one object under `<prefix><service>/<name in hexadecimal>/<id>`. Its content is your file. Its metadata holds the SHA-256 of the file, the moment you state in `captured`, and a description of any serializable type. The store writes content and metadata together, so an archive is complete as soon as it is listed, and an interrupted `save` leaves none.

- `save` never replaces an archive. If the ID is taken, it compares size, digest, capture time and description with the stored ones
- Equal ones mean that an earlier attempt arrived, and `save` returns that archive. Others give `Conflict`
- After any other error, repeat `save` with the same values. A new ID could store the same capture twice
- Keep the file unchanged until `save` returns. Its digest is computed before the upload
- Descriptions are stored as ASCII JSON in object metadata. Amazon S3 allows 2 KB for it
- `retain_until` asks the store to hold the archive. Repeating `save` with a later time extends the hold, and an earlier time changes nothing
- `metadata_name` holds letters, digits and underscores, as Azure accepts no other name

Keep one `ArchiveFormat` for the life of a prefix. With another content type or metadata name, every former archive becomes unreadable to the package.

## [03]-[READING]

`list` returns readable archives, newest capture first, and beside them the unreadable ones as `Unread`. If the store cannot answer for one of them, the whole call fails.

Archives are `Unread` when their content type, digest, capture time or description is missing or has another form, for example after a copy without metadata. `Unread` names the ID, the size and the field. Objects under other keys are ignored.

- `latest` returns the newest archive of a subject and reads only as many as it needs
- `latest` fails with `Unread` while an unreadable archive can be newer than its answer. Choose one from `list`, or save a new one
- If the clock behind `captured` ran ahead of the store, `latest` can differ from the first one of `list`. It is never older than the last one saved
- `open` replaces the content of a file and compares its digest. Use the file only after `Ok`, as it can hold partial or wrong content after an error
- `read_description` returns the description as a type of yours. A description of another shape fails there, and nowhere else

## [04]-[REMOVAL]

`retain` deletes the readable archives of one subject, except its newest by capture time. Run it after a `save` that succeeded, as in the example. It never deletes:
- Archives under a hold. Later runs delete them once the hold has ended
- Unreadable archives, which do not count as one of the newest either
- Archives of another subject, or anything if listing failed

`retain` counts archives without reading their content. If your dumps are broken for longer than you keep them, the last good one is deleted.

- `remove` deletes the archives you pass, such as those of a customer who leaves
- Both go on after a failure. `Unremoved` then holds what was removed, and what is left with its cause
- `retain` also returns `Unremoved` as long as an unreadable archive exists, although it removed the others
- Delete an unreadable archive with `Store::remove`. It takes `Repository::key` of the subject and ID, and the `version`
- `discard_unfinished` deletes the parts that a killed `save` left on S3. Select by ID or age, as it would end a `save` that still runs

## [05]-[TRUST]

`save` returns when the store confirms the upload, and reads nothing back. `open` proves that the content is the file you saved. The digest is stored beside the content, so it finds damage and not a person who may write to the bucket. Whether the file can be restored is for you to test, with `rehearse` of [`zirbana-postgres`](../../databases/postgres/README.md#02-recovery) for a PostgreSQL dump.

Whoever has a login that deletes archives can delete them all. Use `retain_until` or a retention policy on the bucket against that. Archives under it then stay longer than `retain` would keep them.

## [06]-[STORES]

`S3` takes a bucket of [`zirbana-object-storage`](../object-storage/README.md). `Objects` takes any `object_store` client, and its `provider` appears in errors.

| [INDEX] | [SUBJECT]                             | [S3]                                        | [OBJECTS]                                     |
| :-----: | :------------------------------------ | :------------------------------------------ | :-------------------------------------------- |
|  [01]   | One ID saved twice at one moment      | One is stored, except on B2                 | One is stored, except over 16 MiB on Google   |
|  [02]   | `retain_until`                        | Needs Object Lock, which R2 and Spaces lack | Refused, set a retention policy on the bucket |
|  [03]   | Parts of a killed `save`              | Deleted by `discard_unfinished`             | Azure deletes them after a week, Google never |
|  [04]   | Deleted archive in a versioned bucket | Deleted for good                            | Kept as an old version by rules of the bucket |

- In the exceptions of the first row, both calls succeed and the later archive hides or replaces the other. An ID for each capture avoids it
- On Google, a lifecycle rule with `AbortIncompleteMultipartUpload` deletes the parts
- `Archive::hold` is empty with `Objects`. `retain` learns of a hold there when the store refuses the deletion
- `object_store` ends a request after 30 seconds by default. Raise it with `ClientOptions::with_timeout` for large archives on a slow line

On S3, `save` works with a login that can only create. So it does on Google and Azure up to 16 MiB. B2 and larger files need the right to read as well. Without that right, `save` cannot compare a taken ID and returns the error of the store.

Reading on S3 takes `s3:ListBucket` and `s3:GetObject`. Deleting takes `s3:DeleteObject`, or `s3:DeleteObjectVersion` with versions, and holds are visible only with `s3:GetObjectRetention` and `s3:GetObjectLegalHold`. `discard_unfinished` takes `s3:ListBucketMultipartUploads`, `s3:ListMultipartUploadParts` and `s3:AbortMultipartUpload`.
