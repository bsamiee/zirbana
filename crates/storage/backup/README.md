# [BACKUP]

`zirbana-backup` keeps dated copies of a file, such as database dumps, in an S3-compatible bucket, Google Cloud Storage or Azure Blob Storage. It finds the newest copy, proves that its content is what you saved, and deletes those of a schedule by age.

It makes no dump and starts nothing by itself. For PostgreSQL, [`Server::dump`](../../databases/postgres/README.md#02-recovery) makes the file. Backups of a Zirbana deployment are in the [design](../../../docs/design/backup-and-movement.md).

## [01]-[ARCHIVE_A_DUMP]

```toml
[dependencies]
jiff = "1"
uuid = "1"
zirbana-backup = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-object-storage = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

Build with the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml). This function archives a dump, reads it back, and then deletes scheduled archives older than 30 days.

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
    repository.open(&saved, File::options().write(true).create(true).truncate(false).open(copy)?).await?;
    repository.retain(&saved, Duration::from_hours(30 * 24), parallel).await?;
    Ok(())
}
```

Choose a new `id` for each capture and store it with `captured` before the first call. After an interruption, run the function again with the same values. A new ID could store the same capture twice.

- Do not change the file until `save` returns
- State `is_scheduled: false` for an archive somebody asked for, and `retain` never deletes it
- `description` takes any serializable value. Amazon S3 allows 2 KB for it
- `save` reports `Conflict` when an existing ID holds a different capture. A matching retry downloads that version before extending a lock
- Keep one `ArchiveFormat` for the life of a prefix. With another one, the package can no longer read the former archives

Before and after uploading, `save` lists deletion requests for the key. If a deletion overlaps the upload, the file can reach storage but `save` refuses to issue a receipt. If the original sender cannot confirm a deletion by key, choose a new archive ID. Retrying deletion cannot release that ID for writes, reservations or rehearsals.

## [02]-[READING]

`list` returns the archives of a subject, newest first, and beside them those it cannot read as `Unread`. Its `defect` tells why:
- `Field`: metadata is missing or damaged, for example after somebody copied the archive without it
- `Undescribed`: the store refused to describe the archive, with its error in `refusal`. Content can be whole, so look at the rights of the login

`latest` and `latest_matching` compare capture times across eligible current archives. The archive ID breaks ties. A store clock can lag the source, so even an early upload receipt can belong to a later capture.

Both operations return `Unread` when a current archive for the subject is unreadable. Restore read access or select a known copy with `find` or `find_version`. A store failure or a request to slow down returns the store's error.

`download` returns a temporary file at offset zero after comparing its byte count and SHA-256 digest with the receipt. A held version remains readable below a replacement or delete marker. Leave room for one archive in temporary storage.

`open` copies that file into an open destination. Interrupted transfers and digest failures leave the destination untouched. Once copying starts, cancellation lets the local copy finish. A local write error can leave a partial file.

`list`, `find` and `latest` describe current objects. Use `versions` to include earlier versions, including those hidden by delete markers. Save the `Archive` receipt with the result of a capture. Its `version` selects that copy in `find_version` and `open`. PostgreSQL [`rehearse`](../../databases/postgres/README.md#02-recovery) also loads the dump into a server.

`Archive::same_capture` compares the subject, ID, capture time, schedule flag, length, digest and description. `Repository::reviewed` reopens the exact version on the receipt and compares those fields. It returns the current hold, which can change independently.

## [03]-[DELETION]

`retain` counts back from a saved scheduled capture. A missing or changed capture stops retention, including on stores without version IDs. An on-demand capture stays and leaves the schedule unchanged. A separate deletion login can call `prune` with a subject, a retention period and a function that gives a deadline for a temporary copy. Pass `false` to preview deletions and `true` to apply them. Pruning counts back from the latest scheduled capture. Both operations consider current versions only and reread each candidate before deletion.

Call `rehearsed` after a successful restore exercise to keep the latest proven copy. It reserves the subject while publishing proof of the version, contents and capture metadata. Each rehearsal writes its own marker so a delayed deletion can clean up earlier proofs without erasing the new one. Rehearse replacements and copies with older markers that lack the rehearsal ID before pruning.

Before pruning a proven copy, retention reserves the newer copy, rereads it and looks for its proof. The reservation lasts through deletion of the older copy. A missing, changed or unresolved copy cannot displace the last proven copy. Deletion blocks new rehearsals of that revision through proof cleanup.

Call `reserve` with an archive and a fresh request UUID before starting a restore. Call `reserve_subject` with that same UUID when the restore also needs to keep temporary copies or unfinished uploads for a subject. Record the recovery request after reserving every subject and copy. If reservation fails or recovery finishes, `release` ends that request's reservations for the subject. Both reservation methods refuse a released or discarded request.

Writer and deletion logins publish markers and read one another's markers before changing an archive. Unresolved deletions block reservations of those copies. Retry pruning for eligible copies. On stores without version IDs, repeating `remove` deletes whatever now occupies the key.

If proof cleanup fails after deletion, the remaining proof cannot displace another rehearsed copy. Call `unfinished_removal` with the original subject, ID and version to find pending cleanup. When that copy is absent, `finish_removal` removes its proofs and finishes its markers without sending another delete for the archive. A visible replacement at an unversioned key blocks cleanup.

Use `pending` to identify subject reservations, including those left by an interrupted rehearsal. Use `discard_reservation` with the deletion login once no recovery or rehearsal can use the request.

- On-demand copies stay until you `remove` them or supply a deadline to `prune`
- Archives under a hold stay, and later runs delete them once the hold has ended
- Age ends at capture or store receipt, whichever came first. A temporary copy's deadline takes precedence over age
- Unreadable archives stay. `remove` deletes one by its ID. Pass the `version` you read, so that no newer object goes in its place
- When `Undescribed` gives no `version`, deleting by key in a versioned S3 bucket hides the archive and keeps its contents
- `remove` returns `Ok(None)` after deletion and marker cleanup. `Ok(Some(error))` means deletion succeeded and the marker update failed
- `retain` and `prune` return deleted archives and unreadable entries
- `Unremoved` adds failed deletions in `left` and marker failures after deletion in `unsettled`

Whoever has a login that deletes archives can delete them all, and one who can write can replace content and digest. Set `retain_until` or a retention policy on the bucket against that. Repeating `save` can extend `retain_until` and never shorten it.

`discard_unfinished` deletes the parts that a killed `save` left on S3, which cost money. Select them by ID or age, as it also ends a `save` that still runs.

## [04]-[STORES]

`S3` takes a bucket of [`zirbana-object-storage`](../object-storage/README.md). `Objects::new` takes any `object_store` client and supports deletion by key. Enable `azure` or `google` and use `Objects::azure` or `Objects::google` for conditional uploads of any size, reading holds and listing or deleting individual versions.

| [INDEX] | [SUBJECT]                | [S3]                                        | [OBJECTS]                                     |
| :-----: | :----------------------- | :------------------------------------------ | :-------------------------------------------- |
|  [01]   | `retain_until`           | Needs Object Lock, which R2 and Spaces lack | Refused, set a retention policy on the bucket |
|  [02]   | Parts of a killed `save` | Deleted by `discard_unfinished`             | Azure and Google expire unfinished uploads    |
|  [03]   | Deletion by version      | Exact version                               | Azure version ID or Google generation         |

- Give writers distinct IDs on B2 and for files over 16 MiB with `Objects::new` so concurrent writes preserve each copy
- `object_store` ends a request after 30 seconds. For large archives on a slow line, raise `ClientOptions::with_timeout`

Use separate archive writer and deletion logins. B2 and multipart uploads with `Objects::new` also need read access to save. Amazon S3 operations use these permissions.

- `save` uses `s3:PutObject` and `s3:ListBucket` under each subject's `.retention/dispatch/` prefix
- Locking uses `s3:PutObjectRetention`, and extending a hold uses `s3:GetObjectRetention` and read access
- `has_object_lock` uses `s3:GetBucketObjectLockConfiguration`
- `list` and `find` use `s3:ListBucket` and `s3:GetObject`. Hold metadata uses `s3:GetObjectRetention` and `s3:GetObjectLegalHold`
- `find_version`, `download` and `open` use `s3:GetObjectVersion` with a version ID and `s3:GetObject` without one
- `versions` uses `s3:ListBucketVersions` and `s3:GetObjectVersion`
- `retain`, `prune`, `remove`, `unfinished_removal` and `finish_removal` use `s3:ListBucket` to find markers
- Deletion uses `s3:DeleteObjectVersion` with a version ID or `s3:DeleteObject` without one
- `discard_unfinished` uses `s3:ListBucketMultipartUploads`, `s3:ListMultipartUploadParts` and `s3:AbortMultipartUpload`

Retention also creates objects under `.retention/` within each subject's prefix. Grant the deletion login write access to those keys through `s3:PutObject` on Amazon S3 and compatible stores, `storage.objects.create` on Google Cloud Storage, or `Microsoft.Storage/storageAccounts/blobServices/containers/blobs/write` on Azure Blob Storage. Scope object creation to the marker keys where the provider allows it. R2 and B2 can limit long-lived credentials to the archive bucket. B2 applies a key's optional prefix to all its capabilities. [Amazon S3 policies](https://docs.aws.amazon.com/AmazonS3/latest/userguide/security_iam_service-with-iam.html), [Google Cloud IAM](https://docs.cloud.google.com/storage/docs/access-control/iam), [Azure Blob conditions](https://learn.microsoft.com/en-us/azure/storage/blobs/storage-auth-abac-examples), [R2 credentials](https://developers.cloudflare.com/r2/api/tokens/), [B2 application keys](https://www.backblaze.com/docs/en/cloud-storage-application-keys)

Coordinated deletion needs an object store whose API lists newly written objects as soon as their writes succeed. Keep retention markers alongside reservations so interrupted operations can settle.
