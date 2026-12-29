# [OBJECT_STORAGE]

`zirbana-object-storage` creates buckets, brings their access, expiry, lock and web origins to what you state, and transfers files. It works with Amazon S3, Cloudflare R2, DigitalOcean Spaces, Backblaze B2 and servers with the S3 API.

Create, find, adopt, change and remove are operations of [`zirbana-accounts`](../../cloud/accounts/README.md). What a Zirbana deployment does with buckets is in the [design](../../../docs/design/object-storage.md).

## [01]-[STORE_A_FILE]

```toml
[dependencies]
aws-types = "1"
uuid = { version = "1", features = ["v4"] }
zirbana-accounts = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-object-storage = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["transfers"] }
```

Feature `transfers` adds uploads, downloads and bucket archives. Feature `tenants` adds users of a SeaweedFS or RustFS server. Both are optional. Use the nightly Rust in [`rust-toolchain.toml`](../../../rust-toolchain.toml).

This function creates a public bucket on Amazon S3 that deletes its objects after 30 days, and stores a file in it.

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

    buckets.create(("acme-reports", &spec), owner).await?;
    let made = buckets.made(&("acme-reports", &spec), owner).await?.ok_or("the bucket is gone")?;
    let held = Recorded { identity: made.identity, owner: Some(owner), account: None, scope: None };
    buckets.change(&held, &spec, Uuid::new_v4()).await?;

    let upload = Upload { content_type: "application/pdf", metadata: &[], create_only: true, lock: None };
    match storage.upload("acme-reports", "2026/report.pdf", report, upload).await? {
        Uploaded::Stored { .. } => println!("stored"),
        Uploaded::Held => println!("an object has this key"),
    }
    Ok(())
}
```

`create` makes a private bucket, and `change` gives it the settings. Store `owner` before the first call, and use a new one for each bucket. After an interruption, run the function again with the same `owner`, and it continues with the bucket it made.

## [02]-[STORES]

| [INDEX] | [STORE]   | [SUPPLIER]                     | [VERSIONED]       | [APPEND_ONLY]     |
| :-----: | :-------- | :----------------------------- | :---------------- | :---------------- |
|  [01]   | Amazon S3 | `ObjectStorage::aws`           | Yes               | Object Lock       |
|  [02]   | R2        | `buckets::cloudflare::Buckets` | Refused           | R2 lock rule      |
|  [03]   | Spaces    | `ObjectStorage::digitalocean`  | Yes               | Refused           |
|  [04]   | B2        | `buckets::backblaze::Buckets`  | Always            | Object Lock       |
|  [05]   | Others    | `ObjectStorage::compatible`    | If the server can | If the server can |

Every store but Amazon S3 opens with an `aws_sdk::AccessKey` of `zirbana-accounts`. Uploads to R2 and B2 go through the field `storage`. `cloudflare::Buckets::at` reads account and jurisdiction from an R2 endpoint. `ObjectStorage::cloudflare` moves objects alone.

Only Amazon S3 and B2 record your `owner` on the bucket. If the reply to `create` is lost elsewhere, a repeated `create` is refused. Read the bucket with `Lookup::Id`, decide whether it is yours, and call `change` with its identity.

## [03]-[SETTINGS]

`change` compares the bucket with your `BucketSpec` and writes what differs. If it fails halfway, call it again. It refuses a setting that depends on one your login cannot read, which `Bucket::unresolved` lists. `Bucket::changes` returns the differences without writing them. State every setting in each call, as a field you leave out ends public access, expiry, lock or the answers to web pages.

- `public` lets anybody read an object whose key they know. Nobody can list the keys
- `versioned: None` leaves versions as they are, and `Some(false)` stops new ones
- `expiration_days` deletes objects that many days after they were written
- `append_only` holds each object for `expiration_days`, or for 36,500 days without it. B2 holds for 3,000 days at most
- `origins` lists the web origins, such as `https://shop.example.com`, whose pages the bucket answers

Pages of these origins may send GET, HEAD, PUT, POST and DELETE with any header, and read `ETag`, which an upload in parts needs. Browsers alone obey this rule. It gives nobody access, so a page also needs a signed URL or a public object. B2 refuses a rule of 1,000 bytes or more, which limits the number of origins.

Expiry covers objects that already exist. If you add or shorten it, the older ones are deleted and nothing brings them back. In a bucket with versions, an object is hidden first and deleted after the same time again. Unfinished uploads are deleted after seven days.

Policy statement `PublicRead`, lifecycle rule `expiration`, cross-origin rule `browser-access` and R2 lock rule `retention` belong to this package, which replaces them. All others stay. If programs change one bucket at the same moment, a rule can be lost although each reports success. Do not delete the tags `owning-request` and `object-lock-*`, by which the package knows its bucket and its lock.

`remove` and `delete_bucket` refuse a bucket that holds objects or versions. `delete_bucket` ignores ownership. `empty` reads the full version inventory before cancelling unfinished uploads and deleting listed versions and markers. It requires a version ID for each entry and a matching ETag for each unversioned object. It bypasses governance holds with `s3:BypassGovernanceRetention` on S3. Compliance and legal holds can block deletion. Pause writers and retry `empty` after a partial deletion.

### [03.1]-[LOCK]

Object Lock holds versions. A newer version or a delete marker can still hide a held object. On R2, a held object can be neither replaced nor deleted.

No later change ends the holds of Object Lock early:

| [INDEX] | [CHANGE]     | [OBJECT_LOCK]                                              | [R2]                       |
| :-----: | :----------- | :--------------------------------------------------------- | :------------------------- |
|  [01]   | Lock         | Holds existing versions too, from the day of their writing | Holds all objects          |
|  [02]   | Longer time  | Extends all holds                                          | Extends all holds          |
|  [03]   | Shorter time | Leaves holds, new versions get the shorter one             | Frees older objects sooner |
|  [04]   | Unlock       | Leaves holds to their end, then deletes replaced versions  | Frees all objects at once  |

- To keep replaced versions after unlocking, state `versioned: Some(true)`
- Logins with `s3:BypassGovernanceRetention`, or `bypassGovernance` on B2, can end a hold early
- Uploads in parts that began before the lock escape it. `change` then fails and names one. Finish or abort it and call `change` again

`Upload::lock` and `retain_until` hold a single version. In compliance mode, not even the owner of the account can end that hold early.

## [04]-[TRANSFERS]

`ObjectStorage::supports(Capability::Versions)` reports whether the adapter can request an object version inventory. A compatible server can still refuse an operation. Use `has_object_lock` to read the setting of an individual bucket. R2 uses bucket rules and has no S3 version inventory or per-version holds. Spaces supports versions without per-version holds.

With `create_only`, `upload` requests an absent key on stores with conditional writes. `Uploaded::Held` means the key is taken. After a lost reply, identify your object by storing a digest in `metadata` and reading it with `head_object`. Keep the file unchanged until `upload` returns.

- On B2, programs that upload one key at the same moment all succeed, and the last object hides the others
- After an error, the object can exist unless `is_rejected()` is true
- Killed uploads leave parts that cost money. `abort_uploads` deletes them. Select old ones, as a younger upload can still be running
- `select` is asked with the time an upload began, then with the time its last part arrived. Both answers have to select it
- Parts are listed only for an upload that its key and beginning select
- `download` compares checksums on Amazon S3 only. Compare a digest of your own on other stores
- Discard incomplete downloads after an error or interruption
- `list_object_versions` returns versions and delete markers. Select a version by ID in `head_object`, `download` or `delete_object`
- Reads require the returned ID to match the requested one. S3 may omit the ID for an unversioned object selected by `null`
- Deleting without an ID in a versioned bucket hides the object and leaves its storage charges

Presigned URLs and everything else come from the SDK client `ObjectStorage::s3`.

### [04.1]-[BUCKET_ARCHIVES]

`archive_bucket` writes the visible objects to a tar file. Each entry records the source version when available, the bytes and their SHA-256 digest, content headers, user metadata and supported tags. Earlier versions, delete markers and holds stay in the source bucket.

Print the `BucketRestore` from `plan_bucket_restore` to review each addition, replacement and removal. Call `changes()` for counts and `conditions()` for the target store, required headers and limits of the ETag comparison. `BucketError::Unsupported(plan)` identifies the operations that block the whole restore before any write.

Adding a missing key requires `If-None-Match: *`. Replacing or removing a visible object requires `If-Match` with its reviewed ETag. The transfer client sends the upload condition on `PutObject` or on `CompleteMultipartUpload` when it finishes a multipart upload.

| [INDEX] | [STORE]                                  | [PUT_OBJECT] | [COMPLETE_MULTIPART_UPLOAD] | [DELETE_OBJECT] |
| :-----: | :--------------------------------------- | :----------- | :-------------------------- | :-------------- |
|  [01]   | Amazon S3, SeaweedFS and RustFS          | Supported    | Supported                   | Supported       |
|  [02]   | Cloudflare R2                            | Supported    | Supported                   | Refused         |
|  [03]   | Backblaze B2                             | Refused      | Refused                     | Refused         |
|  [04]   | DigitalOcean Spaces and other S3 servers | Requested    | Requested                   | Requested       |

Use `tenants::Server::storage` to identify SeaweedFS or RustFS. Support assumes the [server versions in the placement catalog](../../infrastructure/placement/images.toml) and the service selected at construction. The client does not detect the software behind an endpoint. With `ObjectStorage::compatible` or a client supplied through `From`, the server is unknown.

Requested means the client sends the header but the server might ignore it. No restore retries a rejected condition without the header. [R2](https://developers.cloudflare.com/r2/api/s3/api/) also refuses archives with object tags or website redirects.

Pause other writers during capture and restore, including multipart uploads and changes to tags and holds. Before replacement or removal, the client rereads the revision, including available tags, version ID, modification time, retention and holds. A later edit can leave the ETag unchanged. This includes changes to user metadata, tags, `Content-Type`, `Content-Encoding`, `Content-Disposition`, `Content-Language`, `Cache-Control`, `Expires` and website redirects. The store still applies its lock rules. The final listing compares only keys and ETags.

Pass the saved plan and the same unchanged file to `restore_bucket`. It writes missing and changed objects before removing reviewed keys absent from the archive. In versioned buckets a deletion creates a marker and can hide a held version. The result reports object and byte totals.

After an interruption, retry the same plan to skip completed changes. `plan.covers(&remaining)` rejects a different store type, archive or bucket name, a new operation or a change to a remaining revision or condition. Use the same account and endpoint.

Review a fresh plan after `BucketError::Changed` or `BucketError::Concurrent`. A conditional upload rejected with HTTP 409 or 412 reports a changed key even when the response body is empty. A bodyless 404 while rereading a listed object also reports a change. An explicit `NoSuchBucket` or `NoSuchUpload` during a write returns `BucketError::Transfer`. Inspect the provider error before retrying.

## [05]-[TENANTS]

`tenants::Server` gives each user of SeaweedFS or RustFS one bucket and an access key you choose. `Engine` names the server. `observe` reads the server, `Tenant::plan` compares a user with its `Grant`, and `apply` runs the changes and returns those that failed.

- Keys you do not state are deleted once the new one has listed the bucket. State the old one as `Grant::former` until all programs have switched
- `manage_bucket: false` leaves bucket settings to another grant. The user can upload objects and, unless `append_only` is set, delete them
- Without a grant, the user and its keys are deleted. The bucket keeps its objects and holds, and loses public access, expiry and origins
- Create a key before anybody uses it, and stop its programs before you delete it. RustFS remembers an unknown key for up to a minute
- Start SeaweedFS with `-s3.allowedOrigins=`. By default, it answers pages of every origin at a bucket without `origins`

Call `Server::rotate` with a new key and no retirement to add a bucket login. Call it again with the former ID after clients switch. Use `tenants::seaweedfs::administrators` to write a static administrator configuration and send `SIGHUP` to reload it. On RustFS, use `tenants::rustfs::rotate_service_account` with the root user to issue and retire root service accounts. RustFS reads its own root password at startup.

## [06]-[PERMISSIONS]

- Amazon S3: `s3:CreateBucket`, `s3:TagResource`, `s3:PutBucketOwnershipControls`, `s3:ListBucket` and `s3:DeleteBucketPolicy`
- Amazon S3, settings: `Get` and `Put` of the bucket's tags and of each setting you state
- Amazon S3, lock: `s3:ListBucketVersions`, `s3:ListBucketMultipartUploads`, `s3:GetObjectRetention` and `s3:PutObjectRetention`
- R2: API token with `Workers R2 Storage Write`, and access key with `Admin Read & Write`
- B2: key for all buckets with `listBuckets` and `writeBuckets`
- B2, lock: `readBucketRetentions`, `writeBucketRetentions`, `listFiles`, `readFileRetentions` and `writeFileRetentions`
