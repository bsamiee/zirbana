# [OBJECT_STORAGE]

`zirbana-object-storage` creates a bucket, gives it the access, expiry and lock you state, and transfers large files. It works with Amazon S3, Cloudflare R2, DigitalOcean Spaces, Backblaze B2 and servers with the S3 API. How a Zirbana deployment runs its buckets is in the [design](../../../docs/design/object-storage.md).

## [01]-[USE]

Feature `transfers` adds uploads and downloads, and `seaweedfs` adds users of a SeaweedFS server. Neither is on by default.

```toml
[dependencies]
aws-types = "1"
uuid = { version = "1", features = ["v4"] }
zirbana-accounts = "0.0.0"
zirbana-object-storage = { version = "0.0.0", features = ["transfers"] }
```

Create a public bucket on Amazon S3 that deletes its objects after 30 days, and store a file in it.

```rust
use std::error::Error;
use std::num::NonZero;
use std::path::Path;

use aws_types::SdkConfig;
use uuid::Uuid;
use zirbana_accounts::{Location, Recorded, Supplier};
use zirbana_object_storage::ObjectStorage;
use zirbana_object_storage::buckets::{Bucket, BucketSpec};
use zirbana_object_storage::transfers::{Upload, Uploaded};

async fn publish(config: &SdkConfig, owner: Uuid, report: &Path) -> Result<(), Box<dyn Error>> {
    let storage = ObjectStorage::aws(config, Location::default());
    let buckets: &dyn Supplier<Bucket> = &storage;
    let spec = BucketSpec { public: true, expiration_days: NonZero::new(30), ..BucketSpec::default() };

    buckets.create(("acme-reports", spec), owner).await?;
    let made = buckets.made(&("acme-reports", spec), owner).await?.ok_or("the bucket is gone")?;
    let held = Recorded { identity: made.identity, owner: Some(owner) };
    buckets.change(&held, &spec, Uuid::new_v4()).await?;

    let upload = Upload { content_type: "application/pdf", metadata: &[], create_only: true, lock: None };
    match storage.upload("acme-reports", "2026/report.pdf", report, upload).await? {
        Uploaded::Stored { .. } => println!("stored"),
        Uploaded::Held => println!("an object has this key"),
    }
    Ok(())
}
```

`create` makes a private bucket, and `change` then gives it the settings. Store the `owner` UUID before the first call. With it you can run the whole function again after any interruption, and `create` finds the bucket it made before.

## [02]-[STORES]

Each store is a `Supplier<Bucket>` of [`zirbana-accounts`](../../cloud/accounts/README.md), which describes `discover`, `adopt`, `remove` and the errors.

| [INDEX] | [STORE]   | [SUPPLIER]                     | [OWNER_MARK] | [PUBLIC]         | [VERSIONED]       | [APPEND_ONLY]           |
| :-----: | :-------- | :----------------------------- | :----------- | :--------------- | :---------------- | :---------------------- |
|  [01]   | Amazon S3 | `ObjectStorage::aws`           | Tag          | Bucket policy    | Yes               | Object Lock             |
|  [02]   | R2        | `buckets::cloudflare::Buckets` | None         | `r2.dev` address | Refused           | Lock rule of the bucket |
|  [03]   | Spaces    | `ObjectStorage::digitalocean`  | None         | Bucket policy    | Yes               | Refused                 |
|  [04]   | B2        | `buckets::backblaze::Buckets`  | Bucket info  | Bucket type      | `false` refused   | Object Lock             |
|  [05]   | Others    | `ObjectStorage::compatible`    | None         | Bucket policy    | If the server can | If the server can       |

- Without an owner mark, nobody can tell who made a bucket. After a lost reply, `made` and a repeated `create` are then refused
- Read such a bucket with `Lookup::Id`, decide whether it is yours, and call `change` with its identity
- R2 and B2 have their object operations in the field `storage`
- `cloudflare::Buckets::at` reads account and jurisdiction from an R2 endpoint. `ObjectStorage::cloudflare` moves objects alone, as the S3 API cannot tell who reads a bucket
- `ObjectStorage::from` takes a finished SDK client, and `configured` changes timeouts, retries or checksums of any store

## [03]-[SETTINGS]

`change` reads the bucket, compares it with the `BucketSpec` and writes what differs. A spec that the store cannot represent is refused before anything is written. `Bucket::changes` returns the same list, or every refusal, without a write.

Settings are written one after another. If one fails, the earlier ones stay, and the same `change` finishes the rest. An error that is not `rejected()` means that some can have taken effect.

- `public` lets anybody read an object by its key, and nobody list them. On S3 it opens the public access block of the bucket, not that of the account
- `public` is refused when another policy statement names everybody. A private bucket is refused when such a statement still opens it
- Custom domains keep an R2 bucket public. Disable them first, as a private bucket is refused until then
- `versioned: None` leaves versions as they are. `Some(false)` stops new ones, and is refused once Object Lock is on
- `Bucket::unresolved` lists settings the login could not read. Only a change that needs one of them is refused, and any setting of a bucket whose readers are unknown
- `remove` deletes an empty bucket. Stores refuse it while an object or a version is left

Everything else on the bucket stays. The package takes these names for its own and replaces what it finds under them: policy statement `PublicRead`, lifecycle rule `expiration` and R2 lock rule `retention`. Keep the tags `owning-request` and `object-lock-*`, which are bucket info on B2 beside `expiration-rule`. Without them the package no longer knows its bucket or its lock.

S3 and R2 cannot refuse a write to a policy, a lifecycle or a lock that changed in the meantime. The package reads again after its write and repeats it once if its part is missing. Programs that change one bucket at the same moment can still lose a rule while both report success. B2 refuses the later write, and the package merges it again.

### [03.1]-[EXPIRY]

`expiration_days` deletes objects that many days after they were written. It also covers objects that exist, so adding or shortening it deletes the older ones. Nothing brings them back.

- In a bucket with versions, which every B2 bucket is, the object is hidden first and deleted after the same time again
- Replaced versions go after that time as well, and uploads that stay unfinished go after seven days
- When other rules cover the same objects, the shortest one applies

### [03.2]-[LOCK]

`append_only` holds every object for `expiration_days`, or for 36,500 days without it. B2 holds for 3,000 days at most. What a change does to objects that exist depends on where the store keeps the hold:

| [INDEX] | [CHANGE]    | [S3_B2_AND_OTHERS]                                          | [R2]                          |
| :-----: | :---------- | :---------------------------------------------------------- | :---------------------------- |
|  [01]   | Lock        | Each version is held, counted from the day it was written   | Rule covers all objects       |
|  [02]   | Longer time | Each hold is extended                                       | Rule covers all objects       |
|  [03]   | Shorter     | Holds stay, new versions get the shorter one                | Older objects are free sooner |
|  [04]   | Unlock      | Holds stay to their end, then replaced versions are deleted | All objects are free at once  |

- Object Lock holds versions. A newer version or a delete marker can still hide a held object. On R2 it can be neither replaced nor deleted
- Holds use governance mode, so a login with `s3:BypassGovernanceRetention` (`bypassGovernance` on B2) can end them
- Uploads in parts that began before the lock would escape Object Lock. `change` holds all versions, then fails and names the key of one
- Finish or abort that upload and repeat `change`. Until then the lock is incomplete
- To keep replaced versions after unlocking, state `versioned: Some(true)`
- Somebody else's longer default retention stays, also after unlocking

## [04]-[TRANSFERS]

`upload` sends a file, in parts if it is large. Keep the file unchanged until it returns. With `create_only`, it never replaces an object, and one of many writers of a key succeeds.

| [INDEX] | [RESULT]                | [MEANING]                                                         |
| :-----: | :---------------------- | :---------------------------------------------------------------- |
|  [01]   | `Stored`                | Object is complete, with its version if the bucket keeps versions |
|  [02]   | `Held`                  | Key is taken, possibly by your own object after a lost reply      |
|  [03]   | Error, `rejected()`     | Nothing was stored                                                |
|  [04]   | Error, not `rejected()` | Object can exist                                                  |

To tell your own object from another, put a digest or an ID into `metadata` and read it with `head_object`. Without `create_only`, a repeated upload replaces the object or adds a version.

- B2 has no conditional write. `create_only` looks for the key first, so uploads at the same moment are all stored, and the last one is visible
- Failed uploads remove their parts. Killed processes and dropped futures leave them, and they cost money, but no partial object appears
- `abort_uploads` removes parts by key and by the time the last one arrived. Select by age, as a younger upload can still be running
- `download` returns `None` for a missing object. After an error, the file holds a mixture of old and new bytes
- `download` compares a checksum on Amazon S3 alone. For other stores, compare a digest of your own
- `Upload::lock` and `retain_until` hold one version until a time and need Object Lock on the bucket, which R2 and Spaces lack
- `retain_until` never shortens a hold. In compliance mode, nobody can end a hold early, not even the owner of the account
- `delete_object` without a version hides the object in a bucket with versions. Its content stays and costs money
- Deleting an absent object succeeds. Under an R2 lock rule it gives `Refusal::State`, and for a held version at other stores status 403

`s3` returns the SDK client for everything else. Presigned URLs come from there, by `presigned` of a request.

## [05]-[SEAWEEDFS]

With `seaweedfs`, `Server` gives each user one bucket and an access key of your choice. `observe` reads users and buckets, `Tenant::plan` compares one with its `Grant`, and `apply` runs the changes. It returns the users where a change failed. Plan and apply again to finish them.

- Old keys go only after the new one has listed the bucket. Keep one with `Grant::former` until its programs have switched
- With `append_only`, the user can no longer delete objects or read and write their tags
- `is_read` gives a user access to a bucket that another grant manages. Despite its name, this user can write and delete too
- Without a grant, user and keys go. The bucket stays with its objects and locks, but public access and the `expiration` rule end

## [06]-[PERMISSIONS]

- Amazon S3, create: `s3:CreateBucket`, `s3:TagResource` and `s3:PutBucketOwnershipControls`
- Amazon S3, change: `s3:ListBucket`, and the `Get` and `Put` action of each setting you state and of the bucket's tags
- Amazon S3, end of public access: `s3:DeleteBucketPolicy`, as an empty policy is deleted
- Amazon S3, lock: `s3:ListBucketVersions`, `s3:ListBucketMultipartUploads`, `s3:GetObjectRetention` and `s3:PutObjectRetention` as well
- Without `s3:ListBucket`, S3 answers 403 for a missing object, and `head_object` returns that error in place of `None`
- R2: an API token with `Workers R2 Storage Write`, and an access key with `Admin Read & Write`, as expiry is set through the S3 API
- B2: an application key for all buckets, as B2 lets no key of a single bucket change settings. It needs `listBuckets` and `writeBuckets`
- B2, lock: `readBucketRetentions`, `writeBucketRetentions`, `listFiles`, `readFileRetentions` and `writeFileRetentions` as well
