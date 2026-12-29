# [BACKUP]

`zirbana-backup` keeps dated copies of files, such as database dumps, in an S3-compatible bucket, Google Cloud Storage, Azure Blob Storage or a folder. It finds a copy by subject and time, proves that its contents are what you saved, keeps it while a restore needs it and deletes those of a schedule by age.

It makes no dump and starts nothing by itself. For PostgreSQL, [`Server::dump`](../../databases/postgres/README.md#02-recovery) makes the file. Backups of a Zirbana deployment are in the [design](../../../docs/design/backup-and-movement.md).

## [01]-[ARCHIVE_A_DUMP]

```toml
[dependencies]
jiff = "1"
tempfile = "3"
uuid = "1"
zirbana-backup = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-object-storage = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

Build with the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml). This function archives a dump, reads it back into a folder, and then deletes scheduled archives older than 30 days.

```rust
use std::io;
use std::num::NonZero;
use std::path::Path;
use std::time::Duration;

use jiff::Timestamp;
use tempfile::NamedTempFile;
use uuid::Uuid;
use zirbana_backup::{Capture, Expiry, Pruned, Repository, RepositoryError, Store, Subject};
use zirbana_object_storage::ObjectStorage;

async fn archive_orders(storage: ObjectStorage, id: Uuid, captured: Timestamp, dump: &Path, folder: &Path) -> Result<Pruned, RepositoryError> {
    let repository = Repository::new(Store::s3(storage, "backups".into()), "production/".into());
    let orders = Subject { service: "postgres".into(), name: "orders".into() };
    let capture = Capture {
        subject: &orders,
        id,
        captured,
        expiry: Expiry::Scheduled,
        description: "primary",
        file: dump,
        content_type: "application/x-tar",
        retain_until: None,
    };
    let saved = repository.save(capture).await?;
    let copy = repository.download(&saved, NamedTempFile::new_in(folder)?).await?;
    copy.persist(folder.join("orders.tar")).map_err(io::Error::from)?;
    repository.prune(&orders, Duration::from_hours(30 * 24), NonZero::new(8).unwrap()).await
}
```

Choose a new `id` for each capture and store it with `captured` before the first call. After an interruption, run the function again with the same values. A new ID could store the same capture twice.

- Do not change the file until `save` returns
- `save` reports `Conflict` when an existing ID holds a different capture
- With a matching capture, `save` uploads nothing, reads the stored archive back and can extend its lock
- `prune` returns the archives it deleted, those it failed to delete with the reason, and those it could not read

`expiry` says when pruning deletes an archive.

| [INDEX] | [EXPIRY]        | [DELETED]                                                          |
| :-----: | :-------------- | :----------------------------------------------------------------- |
|  [01]   | `Scheduled`     | Once it is older than the period you keep, except the newest one   |
|  [02]   | `At(timestamp)` | After that time, such as former contents you keep during a restore |
|  [03]   | `Never`         | Only by `remove`, such as an archive somebody asked for            |

`description` takes any serializable value, and `read_description` returns it. `save` compresses it into the metadata of the object. S3-compatible stores hold 2 KB there, Google and Azure 8 KB. JSON of 3 KB usually fits into the 2 KB. What does not fit is refused as `Oversized` before the upload, so put longer data into the file.

## [02]-[READING]

- `list` describes the current archives of one subject or of all, newest first
- `Versions::All` adds earlier versions, also those behind a delete marker
- `Listing::latest` selects the newest archive a predicate accepts, by capture time and then by ID. The clock of the store plays no part
- `find` describes one archive by ID, or an exact version of it
- `refresh` describes the archive of a receipt again, with its present hold. It reports `Conflict` when the store holds another capture there
- `download` fills a temporary file you supply and returns it once length and SHA-256 digest match the receipt. On any failure the file is deleted

Reading writes nothing to the store, so a login that can list and read one prefix is enough to find the latest archive there and download it. Give archives for other readers a repository with its own prefix.

Save the `Archive` that `save` returns with the result of a capture. Its `version` keeps selecting that copy below a replacement or delete marker. PostgreSQL [`rehearse`](../../databases/postgres/README.md#02-recovery) also loads the dump into a server.

`Listing::unread` names archives the repository cannot describe. While there is one, `latest` returns it as an error, as it could be the newest.

- `Malformed`: its metadata is missing or damaged, for example after somebody copied the file without it
- `Undescribed`: the store refused to describe it, with its error in `refusal`. The contents can be whole, so look at the rights of the login

## [03]-[RETENTION]

Writers, restores and pruning jobs can run on machines that never meet, with separate logins. They agree through small entries under `.journal/` beside the archives of a subject. Each one writes its entry first, lists the subject and goes on only when no other entry stands against it.

| [INDEX] | [OPERATION]        | [ENTRY]              | [REFUSED_WHILE]                                              |
| :-----: | :----------------- | :------------------- | :----------------------------------------------------------- |
|  [01]   | `reserve`          | Reservation          | Deletion of the archive is open, or the request was released |
|  [02]   | `record_rehearsal` | Rehearsal            | Deletion of the archive is open                              |
|  [03]   | `remove`           | Deletion             | Reservation covers the archive                               |
|  [04]   | `prune`            | Deletion per archive | Same, or the rehearsed copy it relies on is going away       |
|  [05]   | `save`             | None                 | Deletion of its ID is open                                   |

Before a restore, call `reserve` with the archive and a request UUID you recorded. `Extent::Archive` keeps that archive alone and lets others expire. `Extent::Subject` keeps everything of the subject, including unfinished uploads. Call `release` with the same request when the restore ends.

Also call it when you give up after a failed `reserve`, as its entry stays. A repeated call can fail for a moment while the first one still protects a running restore, so `reserve` never takes an entry back.

Processes can die before they close their entry. `reservations` lists the open requests of restores. `Reserved` and `Deleting` name the `request` that stands in the way, which can also be a deletion. Once you know that its process has ended, `release` closes either kind. A deletion that still runs could take the archive after that. Repeating `remove` or `prune` for the same `version` closes deletions of it that died.

After a restore exercise, call `record_rehearsal`. Pruning keeps the newest archive with a recorded rehearsal until a newer one has its own. The record covers version and contents, so a replacement needs a rehearsal of its own.

- Age counts back from the latest scheduled archive, by its capture time or its arrival at the store, whichever was earlier
- When backups stop, nothing more expires
- `expired` lists what `prune` would delete
- Archives under a hold and unreadable ones stay
- `remove` deletes one archive by its ID. Pass the `version` you read, so that no newer object goes in its place
- Without a `version`, deletion in a versioned bucket hides the archive and keeps its contents
- Deletion by key that lost its reply can still arrive. Its ID takes no new archive until you release that deletion
- `prune` clears the entries of finished operations. After that a released request could reserve again
- Versioned buckets keep cleared entries as hidden versions

`discard_unfinished` deletes what a killed `save` left, which are parts on S3 and copies in a folder. Select them by ID or age, as it also ends a `save` that still runs.

Whoever has a login that deletes archives can delete them all, and one who can write can replace contents and digest. Set `retain_until` or a retention policy on the bucket against that. Repeating `save` can extend `retain_until` and never shorten it.

## [04]-[STORES]

| [INDEX] | [CONSTRUCTOR]    | [STORE]                                                                 | [VERSIONS] | [LOCKS]                |
| :-----: | :--------------- | :---------------------------------------------------------------------- | :--------- | :--------------------- |
|  [01]   | `Store::s3`      | Bucket of [`zirbana-object-storage`](../object-storage/README.md)       | Yes        | Yes, except R2, Spaces |
|  [02]   | `Store::google`  | Google Cloud Storage, with feature `google`                             | Yes        | Policy on the bucket   |
|  [03]   | `Store::azure`   | Azure Blob Storage, with feature `azure`                                | Yes        | Policy on the bucket   |
|  [04]   | `Store::folder`  | Folder of this computer or a mounted share                              | No         | No                     |
|  [05]   | `Store::objects` | Any `object_store` client that keeps metadata and creates conditionally | No         | Policy on the bucket   |

Stores must list an object as soon as its write succeeded. [S3](https://docs.aws.amazon.com/AmazonS3/latest/userguide/Welcome.html#ConsistencyModel), [R2](https://developers.cloudflare.com/r2/reference/consistency/), [Google](https://docs.cloud.google.com/storage/docs/consistency) and [Azure](https://learn.microsoft.com/en-us/azure/storage/blobs/concurrency-manage) guarantee that. The documentation of B2 does not mention it. Mount an NFS share with `actimeo=0`. An operation whose own entry is missing in the listing stops with an error before it changes anything.

- `Objects::part_bytes` is 16 MiB unless you set it, and grows for files of more than 10,000 parts
- `object_store` ends a request after 30 seconds. For large archives on a slow line, raise `ClientOptions::with_timeout` of the client you pass
- Azure and Google delete unfinished uploads after a week. With an S3 or Google client in `Store::objects`, set a lifecycle rule for them
- `Store::folder` keeps `contents` and `metadata.json` of each archive in a folder of its own and publishes it with one rename

B2, and `Store::objects` for files over one part, complete an upload without a condition. When saves of one ID overlap there, a slower one replaces an archive that the other has already confirmed. Its receipt and reservation then name contents that only a versioned bucket still has, which every B2 bucket is. Give each capture an ID of its own.

To restore without this package, download the object. `archive` in its metadata is JSON with capture time, expiry and SHA-256 digest. `description` is JSON in raw DEFLATE and base64.

Use separate logins for writing and deleting archives. On Amazon S3 they need these permissions.

| [INDEX] | [OPERATION]                              | [PERMISSIONS]                                                                                |
| :-----: | :--------------------------------------- | :------------------------------------------------------------------------------------------- |
|  [01]   | All                                      | `s3:ListBucket`                                                                              |
|  [02]   | `save`                                   | `s3:PutObject`                                                                               |
|  [03]   | `retain_until`                           | `s3:PutObjectRetention`, and `s3:GetObjectRetention` to extend a lock                        |
|  [04]   | `list`, `find`, `refresh`, `download`    | `s3:GetObject`, and `s3:GetObjectVersion` for a version                                      |
|  [05]   | `hold` of an archive                     | `s3:GetObjectRetention` and `s3:GetObjectLegalHold`. It stays empty without them             |
|  [06]   | `Versions::All`                          | `s3:ListBucketVersions`                                                                      |
|  [07]   | `reserve`, `release`, `record_rehearsal` | `s3:PutObject` under `.journal/`, and those of `refresh`                                     |
|  [08]   | `remove`                                 | `s3:PutObject` under `.journal/`, `s3:DeleteObject`, `s3:DeleteObjectVersion` for a version  |
|  [09]   | `prune`                                  | Those of `remove`, `list` and `hold`                                                         |
|  [10]   | `discard_unfinished`                     | `s3:ListBucketMultipartUploads`, `s3:ListMultipartUploadParts` and `s3:AbortMultipartUpload` |
|  [11]   | `has_object_lock`                        | `s3:GetBucketObjectLockConfiguration`                                                        |

Saving an archive for the first time needs no read access. A retry does, and so do B2 and files over one part with `Store::objects`. Elsewhere, the deletion login needs to create objects under `.journal/` too: `storage.objects.create` on Google Cloud Storage, `Microsoft.Storage/storageAccounts/blobServices/containers/blobs/write` on Azure. R2 and B2 can limit long-lived credentials to the bucket. B2 applies a key's optional prefix to all its capabilities. [Amazon S3 policies](https://docs.aws.amazon.com/AmazonS3/latest/userguide/security_iam_service-with-iam.html), [Google Cloud IAM](https://docs.cloud.google.com/storage/docs/access-control/iam), [Azure Blob conditions](https://learn.microsoft.com/en-us/azure/storage/blobs/storage-auth-abac-examples), [R2 credentials](https://developers.cloudflare.com/r2/api/tokens/), [B2 application keys](https://www.backblaze.com/docs/en/cloud-storage-application-keys)
