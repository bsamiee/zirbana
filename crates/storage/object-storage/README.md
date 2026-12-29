# [OBJECT_STORAGE]

`zirbana-object-storage` creates buckets, brings their access, expiry, lock and web origins to what you state, and transfers files. It works with Amazon S3, Cloudflare R2, DigitalOcean Spaces, Backblaze B2 and servers with the S3 API. It also runs SeaweedFS and RustFS in Docker, and gives each app on them its own key.

Create, find, adopt, change and remove are operations of [`zirbana-accounts`](../../cloud/accounts/README.md). What a Zirbana deployment does with buckets is in the [design](../../../docs/design/object-storage.md).

## [01]-[STORE_A_FILE]

```toml
[dependencies]
aws-types = "1"
uuid = { version = "1", features = ["v4"] }
zirbana-accounts = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-object-storage = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["transfers"] }
```

| [INDEX] | [FEATURE]   | [ADDS]                                                             |
| :-----: | :---------- | :----------------------------------------------------------------- |
|  [01]   | `client`    | Buckets and objects. On by default, and part of the features below |
|  [02]   | `transfers` | Uploads, downloads and bucket archives                             |
|  [03]   | `tenants`   | Users of a SeaweedFS or RustFS server                              |
|  [04]   | `docker`    | `tenants`, and the server itself in a container                    |

Without any feature, the package is `Endpoint` alone. It holds the URL, region, addressing style and checksum mode of a store, and depends on nothing. Use the nightly Rust in [`rust-toolchain.toml`](../../../rust-toolchain.toml).

This function creates a public bucket on Amazon S3 that deletes its objects after 30 days, and stores a file in it.

```rust
use std::error::Error;
use std::num::NonZero;
use std::path::Path;

use aws_types::SdkConfig;
use uuid::Uuid;
use zirbana_accounts::{Location, ObjectReference, Supplier};
use zirbana_object_storage::ObjectStorage;
use zirbana_object_storage::buckets::{Bucket, BucketSpec};
use zirbana_object_storage::transfers::{Upload, Uploaded};

async fn publish(config: &SdkConfig, owner: Uuid, report: &Path) -> Result<(), Box<dyn Error>> {
    let storage = ObjectStorage::aws(config, Location::default());
    let buckets: &dyn Supplier<Bucket> = &storage;
    let spec = BucketSpec { public: true, expiration_days: NonZero::new(30), ..BucketSpec::default() };

    buckets.create(("acme-reports", &spec), owner).await?;
    let made = buckets.recover(&("acme-reports", &spec), owner).await?.ok_or("the bucket is gone")?;
    let held = ObjectReference { identity: made.identity, owner: Some(owner), account: None, scope: None };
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

Every store but Amazon S3 opens with an `aws_sdk::AccessKey` of `zirbana-accounts`. `ObjectStorage::compatible` takes an `Endpoint`. With a URL alone, `ObjectStorage::from_url` tells S3, R2, Spaces and other servers apart by the host. Uploads to R2 and B2 go through the field `storage`. `cloudflare::Buckets::at` reads account and jurisdiction from an R2 endpoint. `ObjectStorage::cloudflare` moves objects alone.

`ObjectStorage::holder` compares the account you expect with the one that holds a bucket. R2 names it in the host. S3 compares it for a login that can list the bucket. Every other answer is `Holder::Unknown`.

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

`remove` and `delete_bucket` refuse a bucket that holds objects or versions. `delete_bucket` ignores ownership. `empty` reads the full version inventory before cancelling unfinished uploads and deleting listed versions and markers. It requires a version ID for each entry and a matching ETag for each unversioned object. R2 keeps no versions and compares no ETag on deletion, so there it deletes the listed objects as they are. It bypasses governance holds with `s3:BypassGovernanceRetention` on S3. Compliance and legal holds can block deletion. Pause writers and retry `empty` after a partial deletion.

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

`Supplier::<Bucket>::capabilities` says what a store offers: whether it keeps object versions, locks them and for how long, whether it enforces a condition on writes and deletions, and which properties of an object it does not keep. A compatible server can still refuse an operation. Use `has_object_lock` to read the setting of an individual bucket. R2 uses bucket rules and has no S3 version inventory or per-version holds. Spaces supports versions without per-version holds.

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

`snapshot_bucket` lists the visible objects, and `BucketSnapshot::archive` reads those of that listing and writes them to a tar file. Writers pause for the listing alone if every listed object has a version of its own, as `BucketSnapshot::is_versioned` tells. Otherwise they wait until the archive is written. Each entry records the source version when available, the bytes and their SHA-256 digest, content headers, user metadata and supported tags. Earlier versions, delete markers, holds and S3 annotations stay in the source bucket. `omits` is asked for every key. What it selects is neither read nor counted, and a restore into a bucket that has such a key removes it.

In a bucket that keeps versions, the archive holds each object as listed, even when it is replaced or deleted before it is read. Without versions, or for a login that may not read the versioning of the bucket, such an object is left out and named in `BucketCapture::changed`. Use `BucketCapture::complete` where that has to be a failure.

Print the `BucketRestore` from `plan_bucket_restore` to review each addition, replacement and removal. Call `changes()` for counts and `conditions()` for the provider, what it enforces for each kind of change, and the limits of the ETag comparison. `BucketError::Unsupported(plan)` identifies the operations that block the whole restore before any write.

Adding a missing key requires `If-None-Match: *`. Replacing or removing a visible object requires `If-Match` with its reviewed ETag. The transfer client sends the upload condition on `PutObject` or on `CompleteMultipartUpload` when it finishes a multipart upload.

| [INDEX] | [STORE]                                  | [ADD_AND_REPLACE] | [REMOVE]    |
| :-----: | :--------------------------------------- | :---------------- | :---------- |
|  [01]   | Amazon S3, SeaweedFS and RustFS          | Supported         | Supported   |
|  [02]   | Cloudflare R2                            | Supported         | Unsupported |
|  [03]   | Backblaze B2                             | Unsupported       | Unsupported |
|  [04]   | DigitalOcean Spaces and other S3 servers | Requested         | Requested   |

Use `tenants::Server::storage` to identify SeaweedFS or RustFS. Support assumes the [server versions in the placement catalog](../../infrastructure/placement/images.toml) and the service selected at construction. The client does not detect the software behind an endpoint. With `ObjectStorage::compatible` or a client supplied through `From`, the server is unknown.

Requested means the client sends the header but the server might ignore it. No restore retries a rejected condition without the header. [R2](https://developers.cloudflare.com/r2/api/s3/api/) keeps no object tags and no website redirects, and B2 no tags. Archives with them are refused there.

Pause other writers during a restore, including multipart uploads and changes to tags and holds. Before replacement or removal, the client rereads the revision, including available tags, version ID, modification time, retention and holds. A later edit can leave the ETag unchanged. This includes changes to user metadata, tags, `Content-Type`, `Content-Encoding`, `Content-Disposition`, `Content-Language`, `Cache-Control`, `Expires` and website redirects. The store still applies its lock rules. The final listing compares only keys and ETags.

Pass the saved plan and the same unchanged file to `restore_bucket`. It writes missing and changed objects before removing reviewed keys absent from the archive. In versioned buckets a deletion creates a marker and can hide a held version. The result reports object and byte totals.

After an interruption, retry the same plan to skip completed changes. `plan.covers(&remaining)` rejects a different provider, archive or bucket name, a new operation or a change to a remaining revision or condition. Use the same account and endpoint.

Review a fresh plan after `BucketError::Changed` or `BucketError::Concurrent`. A conditional upload rejected with HTTP 409 or 412 reports a changed key even when the response body is empty. A bodyless 404 while rereading a listed object also reports a change. An explicit `NoSuchBucket` or `NoSuchUpload` during a write returns `BucketError::Transfer`. Inspect the provider error before retrying.

## [05]-[SERVERS]

This function starts RustFS in Docker and gives the app `shop` a bucket with its own key. `image` is a `PinnedImage` of `zirbana-registry`. The keys are yours to choose, and the encryption key is 32 random bytes as Base64.

```toml
[dependencies]
secrecy = "0.10"
zirbana-docker = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-object-storage = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["docker"] }
zirbana-registry = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

```rust
#![feature(default_field_values)]

use std::collections::BTreeMap;
use std::error::Error;
use std::num::NonZero;
use std::time::Duration;

use secrecy::SecretString;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_docker::{Docker, Project};
use zirbana_object_storage::buckets::BucketSpec;
use zirbana_object_storage::container::{Container, ServerConfig};
use zirbana_object_storage::tenants::{Engine, Grant, Tenancy};
use zirbana_registry::PinnedImage;

const WITHIN: Duration = Duration::from_secs(60);

async fn serve(
    docker: &Docker,
    project: &Project,
    image: PinnedImage,
    [administrator, app]: [AccessKey<'_>; 2],
    encryption_key: &SecretString,
) -> Result<(), Box<dyn Error>> {
    let engine = Engine::Rustfs;
    let config = ServerConfig { engine, administrator, encryption_key, .. };
    docker.converge(&config.container(project, "objects", image, NonZero::new(8333))).await.map_err(|failures| format!("{failures:?}"))?;

    let name = project.container_name("objects");
    let server = Container { docker, namespace: &project.namespace, name: &name, engine, .. };
    server.bootstrap(administrator, WITHIN).await?;

    let (shop, spec) = (Tenancy::from("shop"), BucketSpec::default());
    server
        .connected(administrator, WITHIN, async |server| {
            let tenant = server.observe([shop], NonZero::<usize>::MIN).await?.remove(&shop).ok_or("no answer for the tenant")??;
            let changes = tenant.plan(shop, Some(Grant { key: app, spec: &spec, .. })).map_err(|refused| format!("{refused:?}"))?;
            let failed = server.apply(&BTreeMap::from([(shop, changes)]), NonZero::<usize>::MIN).await.into_values().next().map(|(_, error)| error);
            failed.map_or(Ok(()), |error| Err(error.into()))
        })
        .await
}
```

`ServerConfig::container` describes the whole container: command, settings, credentials, volume and health check. `published` is the port of the host it answers on, at the loopback address alone. With `None`, only the network of the project reaches it, as behind a proxy. Name the port of that proxy in `Container::proxy`.

- `settings` are flags of SeaweedFS or environment variables of RustFS. They come last, so they win over those this package sets
- `Storage::Durable` keeps the data in a volume named after the container
- `Storage::Disposable` keeps it in a volume that goes with the container, and lets SeaweedFS reserve less for each bucket
- `memory` is a target for the runtime of SeaweedFS. Limit the container itself through `ContainerSpec`
- `encryption_key` encrypts objects written with SSE-S3. Without it, nobody can read them

`Container::bootstrap` makes the administrator on a new server. SeaweedFS reads it from its file. RustFS knows its root user alone until then, with a password this package draws and never shows.

`issue_administrator` makes a second administrator beside the former, and `retire_administrator` ends the former once your programs have switched. Both return when the server answers as asked. `credentials` reads the encryption key from a running container, and on SeaweedFS the administrator too. On RustFS it fails when the container lacks its root password, as `bootstrap` needs that to create an administrator.

### [05.1]-[TENANTS]

`tenants::Server` gives each user one bucket and an access key you choose. `Server::connect` opens a server that runs without Docker. `observe` reads the server, `Tenant::plan` compares a user with its `Grant`, and `apply` runs the changes and returns those that failed.

Plans for a `Grant` always contain `ConfirmAccess`, before any former key is deleted. `apply` then lists the bucket with the granted key. A plan with nothing left to change holds this step alone.

RustFS remembers for up to a minute that it does not know a key. When you delete a key and give it back, clients that used it in between are refused for that long. `apply`, `rotate` and the calls for administrators wait up to 90 seconds until the server knows the key. Any other refusal fails at once.

- Keys you do not state are deleted once the new one has listed the bucket. State the old one as `Grant::former` until all programs have switched
- Users can share a bucket. `Access::Read` lets a user list the bucket and read its objects, and nothing else
- `manage_bucket: false` leaves bucket settings to another grant, and refuses a bucket that does not exist
- Without a grant, the user and its keys are deleted. The bucket keeps its objects and holds, and other users keep their access
- It then also loses public access, expiry and origins. Plan with `bucket: None` in the `Tenant` to leave these settings
- Start SeaweedFS with `-s3.allowedOrigins=`, as `ServerConfig` does. By default, it answers pages of every origin at a bucket without `origins`

Call `Server::rotate` with a new key and no retirement to add a bucket login. Call it again with the former ID after clients switch.

### [05.2]-[LOCKED_BUCKETS]

`append_only` holds the versions of a bucket, and takes deletion and tags from its users. A new version can still hide a held one, so each write also has to carry `If-None-Match: *`, which `tenants::CREATE_ONLY` names. Both servers then answer 412 for a key that is taken.

- RustFS demands the header. The policy of the user refuses a write without it. Only the last step of a multipart upload needs it
- SeaweedFS cannot demand it, as its policies do not see the header. Put a proxy in front that adds it to every PUT and POST

No user of SeaweedFS may reach the server around that proxy. In front of RustFS, it serves clients that do not send the header.

## [06]-[PERMISSIONS]

- Amazon S3: `s3:CreateBucket`, `s3:TagResource`, `s3:PutBucketOwnershipControls`, `s3:ListBucket` and `s3:DeleteBucketPolicy`
- Amazon S3, settings: `Get` and `Put` of the bucket's tags and of each setting you state
- Amazon S3, lock: `s3:ListBucketVersions`, `s3:ListBucketMultipartUploads`, `s3:GetObjectRetention` and `s3:PutObjectRetention`
- R2: API token with `Workers R2 Storage Write`, and access key with `Admin Read & Write`
- B2: key for all buckets with `listBuckets` and `writeBuckets`
- B2, lock: `readBucketRetentions`, `writeBucketRetentions`, `listFiles`, `readFileRetentions` and `writeFileRetentions`
