# [BACKUP]

`zirbana-backup` keeps dated copies of files, such as database dumps, in an S3-compatible bucket, Google Cloud Storage, Azure Blob Storage or a folder. It finds a copy by subject and time, proves that its contents are what you saved, keeps it while a restore needs it and deletes those of a schedule by age.

It makes no dump and starts nothing by itself. For PostgreSQL, [`Instance::dump`](../../databases/postgres/README.md#02-recovery) makes the file. Backups of a Zirbana deployment are in the [design](../../../docs/design/backup-and-movement.md).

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
use std::path::Path;
use std::time::Duration;

use jiff::Timestamp;
use tempfile::NamedTempFile;
use uuid::Uuid;
use zirbana_backup::{Capture, Expiry, Policy, Pruned, Repository, RepositoryError, Store, Subject};
use zirbana_object_storage::ObjectStorage;

async fn archive_orders(storage: ObjectStorage, id: Uuid, captured: Timestamp, dump: &Path, folder: &Path) -> Result<Pruned, RepositoryError> {
    let repository = Repository::new(Store::s3(storage, "backups".into()), "production");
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
    copy.file.persist(folder.join("orders.tar")).map_err(io::Error::from)?;
    let policy = Policy { keep: Duration::from_hours(30 * 24), idle: Duration::from_hours(24) };
    repository.prune(&orders, policy, async || true, async |_| false).await
}
```

Choose a new `id` for each capture and store it with `captured` before the first call. After an interruption, run the function again with the same values. A new ID could store the same capture twice.

- Do not change the file until `save` returns
- `save` reports `Problem::Conflict` when an existing ID holds a different capture
- `RepositoryError::kind` says in the words of `std::io::ErrorKind` what a failure asks of you
- `ResourceBusy` and `Interrupted` can succeed later, and `InvalidData` needs another archive
- With a matching capture, `save` uploads nothing, reads the stored archive back and can extend its lock
- Drop the future of `save` to cancel it. A task of its own then ends the upload, so await `Repository::finished` before the runtime ends
- Parts that S3 did not delete stay for a later `prune`
- Uploads that were complete by then stay, and the next `save` with the same values finds them
- `prune` goes through one subject. Run it for each one, also at the same time
- `Pruned` has the archives it deleted, all that remain with the reason, and since when the subject can be restored
- `findings` of `Pruned` holds the errors of a subject the run went through. A subject it could not list answers with its error
- Repositories read eight archives at once, over all calls and clones together. `with_concurrency` changes that

`expiry` says when pruning deletes an archive.

| [INDEX] | [EXPIRY]        | [DELETED]                                                          |
| :-----: | :-------------- | :----------------------------------------------------------------- |
|  [01]   | `Scheduled`     | Once it is older than the period you keep, except the newest one   |
|  [02]   | `At(timestamp)` | After that time, such as former contents you keep during a restore |
|  [03]   | `Never`         | Only by `remove`, such as an archive somebody asked for            |

`description` takes any serializable value, and `read_description` returns it. `save` compresses it into the metadata of the object. Amazon S3 holds 2 KB there, and R2, Google and Azure 8 KB. JSON of 3 KB usually fits into the 2 KB. Stores refuse more and then keep nothing, so put longer data into the file.

## [02]-[READING]

- `list` describes the current archives of one subject or of all, newest first
- `Versions::All` adds earlier versions, also those behind a delete marker
- `subjects` names the subjects that have an archive. It reads the names of the objects alone, and finds none in a bucket that is gone
- `find` describes the archive a `Selection` names, and answers `None` when there is none
- `Selection` reads `latest`, a UUID or `UUID@VERSION`, and comes from an `ArchiveId` or a UUID too
- `latest` goes by capture time and then by ID. The clock of the store plays no part. Archives with an end of their own (`Expiry::At`) are passed over
- `Listing::latest` takes a predicate of yours in place of that rule, such as a latest capture time
- `id` of an archive is its `ArchiveId`, a UUID with the `version` a store with versions gave it. Without a `version`, it means the current one
- `refresh` describes the archive of a receipt again, with its present hold. It reports `Problem::Conflict` when the store holds another capture there
- `download` fills a temporary file you supply and returns it as `file` of a `Download` once length and SHA-256 digest match the receipt
- `download` deletes the file on any failure

This restores what was current a day ago:

```rust
let yesterday = Timestamp::now() - SignedDuration::from_hours(24);
let archive = repository.list(Some(&orders), Versions::Current).await?.latest(|archive| archive.captured <= yesterday)?;
```

Reading writes nothing to the store, so a login that can list and read one prefix is enough to find the latest archive there and download it. Give archives for other readers a repository with its own prefix.

Save the `Archive` that `save` returns with the result of a capture. Its `id` keeps selecting that copy below a replacement or delete marker. PostgreSQL [`rehearse`](../../databases/postgres/README.md#02-recovery) also loads the dump into a server.

`Listing::unread` names archives the repository cannot describe, each with the `reason`. While there is one, `latest` returns it as an error, as it could be the newest.

- With `bytes`: its metadata is missing or damaged, for example after somebody copied the file without it
- Without `bytes`: the store refused to describe it. The contents can be whole, so look at the rights of the login

## [03]-[RETENTION]

Writers, restores and pruning jobs can run on machines that never meet, with separate logins. They agree through small entries under `.journal/` beside the archives of a subject. Each one writes its entry first, lists the subject and goes on only when no other entry stands against it.

| [INDEX] | [OPERATION]        | [ENTRY]              | [REFUSED_WHILE]                                              |
| :-----: | :----------------- | :------------------- | :----------------------------------------------------------- |
|  [01]   | `reserve`          | Reservation          | Deletion of the archive is open, or the request was released |
|  [02]   | `record_rehearsal` | Rehearsal            | Deletion of the archive is open                              |
|  [03]   | `remove`           | Deletion             | Reservation covers the archive                               |
|  [04]   | `prune`            | Deletion per archive | Same, or the rehearsed copy it relies on is going away       |
|  [05]   | `save`             | None                 | Deletion of its ID is open                                   |
|  [06]   | `leased`           | Lease                | Another lease on the subject has not ended                   |

Before a restore, call `reserve` with the archive and a request UUID you recorded. `Extent::Archive` keeps that archive alone and lets others expire. `Extent::Subject` keeps everything of the subject, including unfinished uploads. Call `release` with the same request when the restore ends.

Also call it when you give up after a failed `reserve`, as its entry stays. A repeated call can fail for a moment while the first one still protects a running restore, so `reserve` never takes an entry back.

Processes can die before they close their entry. `prune` asks `has_ended` about the request of each reservation it finds, releases those you answer with `true`, and deletes what they alone kept. It asks after it has read the entries, so a restore that began meanwhile is never taken for one that ended, as long as you record its request before you call `reserve`.

`Problem::Needed` says with a [`Need`](#03-retention) why `remove` was refused, such as a reservation or a hold of the store. `Need::Reserved` and `Problem::Deleting` name the `request` that stands in the way, which can also be a deletion. Once you know that its process has ended, `release` closes either kind. A deletion that still runs could take the archive after that. For a deletion of one `version` that died, `prune` looks for that version: it closes the deletion when the version is gone, and otherwise deletes what is left.

`preview` asks `has_ended` as well and gives the result of `prune` without writing. The `Need` of an archive in `remaining` is the reason why it is still there after the run.

| [INDEX] | [NEED]      | [ARCHIVE]                                                                 |
| :-----: | :---------- | :------------------------------------------------------------------------ |
|  [01]   | `Recent`    | Scheduled and no older than `keep`, which always holds for the newest     |
|  [02]   | `Until`     | Its `Expiry::At` is still to come                                         |
|  [03]   | `Requested` | `Expiry::Never`                                                           |
|  [04]   | `Held`      | Store keeps it, with the `Hold`                                           |
|  [05]   | `Reserved`  | Restore with this request needs it                                        |
|  [06]   | `Proven`    | Newest one with a recorded rehearsal, or its successor is just going away |
|  [07]   | `Overdue`   | Nothing needs it. Its deletion failed, or the run had to stop before it   |

- Age counts back from the latest scheduled archive, by its capture time or its arrival at the store, whichever was earlier
- When backups stop, nothing more expires
- `restorable_since` is the capture time of the oldest archive left, also of an overdue one
- Unreadable archives stay. They are in `findings` alone, as nobody knows their capture time
- `prune` asks `admit` when it begins a subject, before each release, before each deletion and before it ends uploads
- Answer `false` once your process may no longer delete, for example without its lease, and keep to that answer
- `findings` then has `RepositoryError::Unreached`, and `remaining` the archives the run left as `Overdue`
- Subjects the run did not begin answer with `RepositoryError::Unreached` alone
- `prune` ends uploads that a killed `save` left longer ago than `idle`, which are parts on S3 and copies in a folder. A week is the default
- Choose `idle` longer than your longest upload takes, as `prune` also ends a `save` that still runs
- `remove` deletes one archive by its `ArchiveId`. Pass the `version` you read, so that no newer object goes in its place
- Without a `version`, deletion in a versioned bucket hides the archive and keeps its contents
- Deletion by key that lost its reply can still arrive. `save` uploads and confirms no archive with its ID until you release that deletion
- `prune` clears the entries of finished operations. After that a released request could reserve again
- Versioned buckets keep cleared entries as hidden versions

### [03.1]-[REHEARSALS]

Restore an archive from time to time to know that you can. Pruning keeps the newest one that was restored until a newer one was.

```rust
let download = repository.download(&archive, NamedTempFile::new_in(folder)?).await?;
let (rehearsal, proof) = download.rehearse(async |dump| restore_and_count(dump).await).await?;
repository.record_rehearsal(proof).await?;
```

- Your closure gets the file and returns what it checked, which `Rehearsal::checked` holds
- Processes killed meanwhile leave that file behind. What they left in the store hinders neither the next rehearsal nor a deletion
- `took` adds up download and restore. What you wait for between them, such as a lock on the server, does not count
- Only a closure that succeeded gives a `Proof`, so nobody can record a restore that failed
- Records cover version and contents, so a replacement needs a rehearsal of its own
- `Rehearsal::timed` makes the same record of a restore that reads no archive of this package

### [03.2]-[LEASES]

Tools that rewrite an index in the store, such as pgBackRest, must not run twice at a time. `leased` runs your work while no other lease on the subject is current, on any machine and without conditional writes:

```rust
let terms = Terms { patience: Duration::from_mins(5), .. };
let expired = repository.leased(&subject, terms, async || expire_backups().await).await??;
```

`leased` returns what your work returned, so the first `?` is for the lease and the second one for the work.

- Leases end `term` after their last renewal, 10 minutes by default. Processes that died hold others up for that long at most
- Each lease states its own `term` in the store, so others wait for it whatever term they ask for
- Other callers get `RepositoryError::Leased` with the `request` in their way, or try again as long as their pauses fit into `patience`
- Callers that meet all step back, and wait for different times
- Renewals come every quarter of `term`. When none succeeds in time, your work is dropped and the answer is `RepositoryError::Lapsed`
- That happens a quarter of `term` before the lease ends. Use it to end processes the work started elsewhere, as a dropped future stops none
- Ages come from the times the store noted, so the clocks of the machines do not matter. Some stores note whole seconds, so choose minutes
- Time a machine is suspended counts. Its own clock and the wall clock are compared every second
- Machines that wake too late for their lease drop your work within that second
- What they write before it can meet the work of the next holder. No store can refuse that
- `release` with the `request` of a lease ends it at its next renewal, with the work it holds
- Leases hold up neither `reserve`, `prune` nor a rehearsal of the subject, and these hold up no lease
- Only a login that may delete can clear the entries of ended leases. `prune` does that for the subjects it gets, also for one without archives

### [03.3]-[LOCKS]

Whoever has a login that deletes archives can delete them all, and one who can write can replace contents and digest. Set `retain_until` of a `Capture` against that, or a retention policy on the bucket.

- `has_object_lock` says whether the bucket can hold single archives until a date
- In a store that cannot, `save` refuses `retain_until` before the upload
- Locks take effect with the upload. `Repository::retain_until` extends one later, and so does repeating `save`. Neither shortens it
- Locks have the strictest mode of each store: compliance at S3, `Locked` at Google and Azure
- No login can lift a lock before its date, which counts in whole seconds and is rounded up
- Locks at Google and Azure are written from the documentation of both and tried against stand-ins alone
- Before you rely on locks there, lock one archive for a minute in a bucket of yours
- `hold` of an archive is the last date of its own lock and a retention policy at Google
- For a legal hold, or a hold without a date, `hold` is `Indefinite`

## [04]-[STORES]

| [INDEX] | [CONSTRUCTOR]   | [STORE]                                                           | [VERSIONS]  | [LOCKS]                            |
| :-----: | :-------------- | :---------------------------------------------------------------- | :---------- | :--------------------------------- |
|  [01]   | `Store::s3`     | Bucket of [`zirbana-object-storage`](../object-storage/README.md) | Yes         | Object Lock. None at R2 and Spaces |
|  [02]   | `Store::google` | Google Cloud Storage over its SDK, with feature `google`          | Yes         | Object retention of the bucket     |
|  [03]   | `Store::azure`  | Container of Azure Blob Storage, with feature `azure`             | Yes         | Version-level immutability         |
|  [04]   | `Store::folder` | Folder of this computer or a mounted share                        | No          | None                               |
|  [05]   | `Store::new`    | Your own implementation of `Backend`                              | Your choice | Your choice                        |

`Store::google` takes the clients `Storage` and `StorageControl` of its SDK. `Store::open` opens S3, Google or Azure from a [`Bucket`](../../cloud/accounts/README.md), which knows its endpoint and login.

`Backend` is the contract of a store. It lists, describes, creates, downloads and removes objects under a key, each with its record and a version where the store keeps them. `create` stores an object only while its key is free and answers `Uploaded::PreconditionFailed` otherwise. A store that locks single objects implements `has_object_lock` and `retain_until` too. `create` gets a `retain_until` only where `has_object_lock` is true, and has to lock the object with its upload. A store that uploads in parts implements `finished` and `discard`. Failures are a `ProviderError` of [`zirbana-accounts`](../../cloud/accounts/README.md).

Stores must list an object as soon as its write succeeded. [S3](https://docs.aws.amazon.com/AmazonS3/latest/userguide/Welcome.html#ConsistencyModel), [R2](https://developers.cloudflare.com/r2/reference/consistency/), [Google](https://docs.cloud.google.com/storage/docs/consistency) and [Azure](https://learn.microsoft.com/en-us/azure/storage/blobs/concurrency-manage) guarantee that. The documentation of B2 does not mention it. Mount an NFS share with `actimeo=0`. An operation whose own entry is missing in the listing stops with an error before it changes anything.

- `Store::azure` sends blocks of 4 MiB. They grow for archives above 195 GiB, as a blob holds 50,000 of them
- `Store::google` resumes an upload where its connection broke, however long it runs, and gives up after ten attempts
- Azure refuses to delete the current version of a blob, so `Store::azure` makes it a former one first
- When the process dies in between, the next `prune` of the subject deletes that version
- Azure can lock an archive just then. `prune` names it with `Need::Held` until the lock has ended, and `list` shows it among `Versions::All` alone
- Canceled uploads leave nothing behind at S3 and in a folder
- Azure has no request that discards the blocks of an unfinished upload, and the SDK of Google keeps the address of its upload to itself
- Both suppliers delete such uploads after a week, as after a kill
- At S3 and in a folder, the next `save` of the same subject does that, if its login may. `prune` does it sooner
- `Store::folder` keeps `contents` and `metadata` of each archive and each entry in a folder of its own and publishes it with one rename

B2 completes an upload without a condition. When saves of one ID overlap there, a slower one replaces an archive that the other has already confirmed. Its receipt and reservation then name contents that only a versioned bucket still has, which every B2 bucket is. Give each capture an ID of its own.

To restore without this package, download the object. `archive` in its metadata, and the file `metadata` in a folder, is JSON in raw DEFLATE and base64, with the capture time, expiry, SHA-256 digest and description of the archive.

Use separate logins for writing and deleting archives. On Amazon S3 they need these permissions.

| [INDEX] | [OPERATION]                                      | [PERMISSIONS]                                                                |
| :-----: | :----------------------------------------------- | :--------------------------------------------------------------------------- |
|  [01]   | All                                              | `s3:ListBucket`                                                              |
|  [02]   | `save`                                           | `s3:PutObject`, and those of rows 11 and 12 to end what a killed `save` left |
|  [03]   | `retain_until`                                   | `s3:PutObjectRetention`, and `s3:GetObjectRetention` to extend a lock        |
|  [04]   | `list`, `find`, `refresh`, `preview`, `download` | `s3:GetObject`, and `s3:GetObjectVersion` for a version                      |
|  [05]   | `hold` of an archive                             | `s3:GetObjectRetention`, `s3:GetObjectLegalHold`. Empty without them         |
|  [06]   | `Versions::All`                                  | `s3:ListBucketVersions`                                                      |
|  [07]   | `reserve`, `release`, `record_rehearsal`         | `s3:PutObject` under `.journal/`, and those of `refresh`                     |
|  [08]   | `leased`                                         | `s3:PutObject` under `.journal/`                                             |
|  [09]   | `remove`                                         | Those of `leased`, `s3:DeleteObject`, `s3:DeleteObjectVersion` for a version |
|  [10]   | `prune`                                          | Those of `remove`, `list` and `hold`                                         |
|  [11]   | `prune`, to find unfinished uploads              | `s3:ListBucketMultipartUploads`, `s3:ListMultipartUploadParts`               |
|  [12]   | `prune`, to end unfinished uploads               | `s3:AbortMultipartUpload`                                                    |
|  [13]   | `has_object_lock`, `save` with `retain_until`    | `s3:GetBucketObjectLockConfiguration`                                        |

Elsewhere these rights go beyond reading, writing and deleting objects:

| [INDEX] | [OPERATION]                   | [GOOGLE_CLOUD_STORAGE]                      | [AZURE_BLOB_STORAGE]                                     |
| :-----: | :---------------------------- | :------------------------------------------ | :------------------------------------------------------- |
|  [01]   | `save` with `retain_until`    | `storage.objects.setRetention`              | `blobs/immutableStorage/runAsSuperUser/action`           |
|  [02]   | `Repository::retain_until`    | Same, with `storage.objects.update`         | Same                                                     |
|  [03]   | Over an `Unlocked` retention  | `storage.objects.overrideUnlockedRetention` | Same                                                     |
|  [04]   | `has_object_lock`, and row 01 | `storage.buckets.get`                       | `containers/read`                                        |
|  [05]   | `reserve`, `leased`, `remove` | `storage.objects.create` under `.journal/`  | `blobs/write` under `.journal/`                          |
|  [06]   | `remove` and `prune`          | `storage.objects.delete` alone              | `blobs/deleteBlobVersion/action` where versions are kept |

Actions of Azure begin with `Microsoft.Storage/storageAccounts/blobServices/`. Containers with locks keep versions. `Storage Blob Data Owner` is the smallest built-in role that can lock a blob or delete a version. With `Storage Blob Data Contributor`, each deletion in a container with versions is refused, and the archive stays as it is.

Saving an archive for the first time needs no read access. A retry does, as does an ID whose former archive was deleted, and so does B2. The deletion login creates objects under `.journal/` in every store. R2 and B2 can limit long-lived credentials to the bucket. B2 applies a key's optional prefix to all its capabilities. [Amazon S3 policies](https://docs.aws.amazon.com/AmazonS3/latest/userguide/security_iam_service-with-iam.html), [Google Cloud IAM](https://docs.cloud.google.com/storage/docs/access-control/iam), [Google object retention](https://docs.cloud.google.com/storage/docs/object-lock), [Azure immutability](https://learn.microsoft.com/en-us/azure/storage/blobs/immutable-version-level-worm-policies), [Azure versions](https://learn.microsoft.com/en-us/azure/storage/blobs/versioning-overview), [Azure Blob conditions](https://learn.microsoft.com/en-us/azure/storage/blobs/storage-auth-abac-examples), [R2 credentials](https://developers.cloudflare.com/r2/api/tokens/), [B2 application keys](https://www.backblaze.com/docs/en/cloud-storage-application-keys)
