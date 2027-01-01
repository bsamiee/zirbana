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
|  [03]   | `servers`   | Buckets and users of a SeaweedFS or RustFS server                  |
|  [04]   | `docker`    | `servers`, and the server itself in a container                    |

Without any feature, the package is `Endpoint` and `Engine` with the `PORT` and `REGION` of a SeaweedFS or RustFS server. `Endpoint` holds the URL and region of a store, whether it takes the bucket in the host name, its checksum mode and its certificate authority. Use the nightly Rust in [`rust-toolchain.toml`](../../../rust-toolchain.toml).

This function creates a public bucket on Amazon S3 that deletes its objects after 30 days, and stores a file in it.

```rust
use std::error::Error;
use std::num::NonZero;
use std::path::Path;
use std::time::Duration;

use aws_types::SdkConfig;
use uuid::Uuid;
use zirbana_accounts::{Provider, Supplier};
use zirbana_object_storage::ObjectStorage;
use zirbana_object_storage::buckets::{Bucket, BucketSpec};
use zirbana_object_storage::transfers::{Condition, Properties, Upload, Uploaded};

async fn publish(config: &SdkConfig, owner: Uuid, report: &Path) -> Result<(), Box<dyn Error>> {
    let storage = ObjectStorage::open(Provider::Aws, config);
    let buckets: &dyn Supplier<Bucket> = &storage;
    let spec = BucketSpec { public: true, expiration_days: NonZero::new(30), ..BucketSpec::default() };

    buckets.order(&("acme-reports", &spec), owner, None, Duration::from_mins(5)).await?;

    let properties = Properties { content_type: Some("application/pdf".to_owned()), ..Properties::default() };
    let upload = Upload { properties, condition: Condition::Absent, ..Upload::default() };
    match storage.object("acme-reports", "2026/report.pdf").upload(report, upload).await? {
        Uploaded::Stored { .. } => println!("stored"),
        Uploaded::PreconditionFailed => println!("an object has this key"),
    }
    Ok(())
}
```

`Supplier::order` makes a private bucket and then gives it the settings. Store `owner` before the first call, and use a new one for each bucket. After an interruption, run the function again with the same `owner`, and it continues with the bucket it made.

## [02]-[STORES]

| [INDEX] | [STORE]   | [SUPPLIER]                     | [VERSIONS]        | [LOCK]            |
| :-----: | :-------- | :----------------------------- | :---------------- | :---------------- |
|  [01]   | Amazon S3 | `ObjectStorage::open`          | Yes               | Object Lock       |
|  [02]   | R2        | `buckets::cloudflare::Buckets` | Refused           | R2 lock rule      |
|  [03]   | Spaces    | `Endpoint::open`               | Yes               | Refused           |
|  [04]   | B2        | `buckets::backblaze::Buckets`  | Always            | Object Lock       |
|  [05]   | Others    | `Endpoint::open`               | If the server can | If the server can |

With a URL and an `aws_sdk::AccessKey` of `zirbana-accounts`, open the store with `Endpoint::new(url, region).open(key)?`. The host tells whether it is S3, R2, Spaces, B2 or another server. `ObjectStorage::open` takes the supplier and an `SdkConfig` of AWS, whose login can also be a role. What the store offers and how it is addressed follow from the supplier.

Buckets at R2 and B2 have settings that their S3 API does not cover, so manage them with `cloudflare::Buckets` and `backblaze::Buckets`. The field `storage` of both moves the objects. `cloudflare::Buckets::open` takes the endpoint that Cloudflare shows with the access key, as account and jurisdiction stand in its host. `backblaze::Buckets::bucket` gives other clients the endpoint and login of a bucket.

`ObjectStorage::within` sets the region of requests and listings. Without a region in it, the listing covers all regions of the account. `with_concurrency` sets how many buckets, objects or users an operation reads or changes at once, which are 16 by default.

If a private authority signed the certificate of a store, put the PEM certificates of that authority in `Endpoint::authority`. They replace the public authorities. State the old and the new authority together while a store changes its certificate. `open` refuses one that it cannot read.

Only Amazon S3 and B2 record your `owner` on the bucket, so `order` finds the one it made when a reply was lost. Elsewhere it refuses a bucket that has the name. Read it with `Lookup::Id`, decide whether it is yours, and call `change` with its identity. `create` alone refuses every name the account already has.

## [03]-[SETTINGS]

`change` compares the bucket with your `BucketSpec` and writes what differs. If it fails halfway, call it again. `compare` returns the differences without writing them. State every setting in each call, as a field you leave out ends public access, expiry, lock or the answers to web pages.

- `public` lets anybody read an object whose key they know, and nobody can list the keys
- Bucket policies state `public`, and the access block of the bucket ignores public ACLs, whoever set them
- While `public` is `false`, that block also refuses policies that would open the bucket, and closes one that somebody opened before
- Without that block, the ACL of a bucket lets anybody list its keys, and that of an object lets anybody read it
- Uploads with a public ACL are still taken
- DigitalOcean Spaces has no access block, so ACLs count there also when `public` is `false`
- `versions` leaves versions as they are by default. `Enabled` keeps replaced and deleted objects, `Suspended` stops that, and `Locked` holds them too
- `expiration_days` deletes objects that many days after they were written
- `unfinished_upload_days` ends uploads in parts that many days after they began. State `BucketSpec::UNFINISHED_UPLOAD_DAYS` for seven
- `origins` lists the web origins, such as `https://shop.example.com`, whose pages the bucket answers

Pages of these origins may send GET, HEAD, PUT, POST and DELETE with any header, and read `ETag`, which an upload in parts needs. Browsers alone obey this rule. It gives nobody access, so a page also needs a signed URL or a public object. B2 refuses a rule of 1,000 bytes or more, which limits the number of origins.

`Versions::Locked` holds each version for `expiration_days`, or for 36,500 days without it. B2 holds for 3,000 days at most.

`Bucket::settings` returns what a bucket has. A setting that the store does not know is `None`. One that your login cannot read is `None` too, and `unresolved` gives the reason. `change` refuses whatever depends on such a setting and leaves it as it is.

Expiry covers objects that already exist. If you add or shorten it, the older ones are deleted and nothing brings them back. In a bucket with versions, an object is hidden first and deleted after the same time again. Unfinished uploads end after seven days, unless you state another time.

Parts of an unfinished upload stay in the store, which charges for them, until something ends it. A bucket without `expiration_days` and `unfinished_upload_days` keeps them. If another rule of the whole bucket ends them in time, as R2 sets one in each new bucket, no second one is written. When the store has no such rule, or does not show its rules to your login, nothing is written or refused.

Policy statement `PublicRead`, lifecycle rule `expiration`, cross-origin rule `browser-access` and R2 lock rule `retention` belong to this package, which replaces them. All others stay. The access block stays as it is after a bucket is given up. If programs change one bucket at the same moment, a rule can be lost although each reports success. Do not delete the tags `owning-request` and `object-lock-*`, by which the package knows its bucket and its lock.

`remove` and `delete_bucket` refuse a bucket that holds objects or versions. `delete_bucket` ignores ownership.

`empty` aborts unfinished uploads and deletes what it lists, 1,000 objects or versions at a time for each request that `with_concurrency` allows. An object without a version of its own is deleted only while its ETag is the listed one, so an object replaced meanwhile stays and the call fails. R2 and B2 compare no ETag on deletion. On B2 every object has a version, and on R2 the listed keys are deleted as they are. S3 and R2 take 1,000 objects per request, other stores one.

`empty` bypasses governance holds, with `s3:BypassGovernanceRetention` on S3. Compliance and legal holds can block it. Pause writers, and call it again after a partial deletion.

### [03.1]-[LOCK]

Object Lock holds versions. A newer version or a delete marker can still hide a held object. On R2, a held object can be neither replaced nor deleted.

No later change ends the holds of Object Lock early:

| [INDEX] | [CHANGE]     | [OBJECT_LOCK]                                              | [R2]                       |
| :-----: | :----------- | :--------------------------------------------------------- | :------------------------- |
|  [01]   | Lock         | Holds existing versions too, from the day of their writing | Holds all objects          |
|  [02]   | Longer time  | Extends all holds                                          | Extends all holds          |
|  [03]   | Shorter time | Leaves holds, new versions get the shorter one             | Frees older objects sooner |
|  [04]   | Unlock       | Leaves holds to their end, then deletes replaced versions  | Frees all objects at once  |

- To keep replaced versions after unlocking, state `Versions::Enabled`
- Logins with `s3:BypassGovernanceRetention`, or `bypassGovernance` on B2, can end a hold early
- Uploads in parts that began before the lock escape it. `change` then fails and names one. Finish or abort it and call `change` again

Lock rules of others stay, and are made longer if they hold for less than you state. That also covers a rule of S3 that waits for an [event](https://docs.aws.amazon.com/AmazonS3/latest/userguide/object-lock.html).

`Upload::lock` and `Object::retain_until` hold a single version, and never shorten a hold. In compliance mode, not even the owner of the account can end that hold early.

## [04]-[TRANSFERS]

`ObjectStorage::object` gives the address of an object, which has its operations: `head`, `upload`, `download`, `delete`, `retain_until` and `signed_address`. State a version with it as `Object { version: Some(id), ..storage.object(bucket, key) }`. Errors name the whole address.

`Supplier::<Bucket>::capabilities` says what a store offers: whether it keeps object versions, locks them and for how long, whether it enforces a condition on writes and deletions, whether it compares the checksum of a whole object, and which properties of an object it does not keep. An upload with tags or a website redirect is refused where the store would drop them. A compatible server can still refuse an operation. Use `has_object_lock` to read the setting of an individual bucket. R2 uses bucket rules and has no S3 version inventory or per-version holds. Spaces supports versions without per-version holds.

`Properties` are the content headers, user metadata and tags of an object. `Condition::Absent` stores it only if the key is free, and `Condition::Matches` only over the object with that ETag. `Uploaded::PreconditionFailed` means that the key is taken or the ETag is another one. The client repeats a request whose reply was lost, so the object there can also be yours. Identify it by a digest in `metadata`, which `head` returns. `Upload::section` sends only those bytes of the file.

S3, R2, SeaweedFS and RustFS compare each upload with a CRC-64/NVME checksum of the bytes the client read. State your own in `Upload::checksum`, in Base64, and the store also refuses a file that changed before or during the upload. A compatible server compares checksums if `Endpoint::checksums` is `WhenSupported`. Elsewhere `checksum` is refused.

Every other store gets a `Content-MD5` with each request, for parts too. S3 and [B2](https://github.com/backblaze-b2-samples/b2-object-lock-incident-evidence) refuse an upload to a locked bucket without a checksum, also when only the default retention of the bucket locks it. The digest of a file below 16 MiB is calculated in memory.

If you drop the future of an upload, for example at a timeout, its parts are deleted in the background. Await `ObjectStorage::finished` before your runtime ends. It asks again for every upload whose parts could not be deleted, also after a failed upload, and its error names what is left. It knows the uploads of this storage and of its clones. One made with `configured` or `within` has its own. The same holds for a restore.

Transfers have no time limit, as a part takes as long as the connection needs. A connection that stands still for some seconds ends its request, and so does a store that received a whole request and is silent for 5 minutes. The client repeats a request within seconds, so a longer interruption ends the transfer. State more attempts with `RetryConfig` through `configured`, and a limit of your own around the future. All transfers of a process share one budget of memory, a quarter of what the computer or container has.

- B2 enforces no condition. `upload` reads the key before it writes, and programs that write at the same moment all succeed
- After an error, the object can exist unless `is_rejected()` is true
- Killed processes leave parts that cost money. `abort_uploads` deletes them. Select old ones, as a younger upload can still be running
- Its answer has an error for each upload that it could not end
- `select` is asked with the time an upload began, then with the time its last part arrived. Both answers have to select it
- Parts are listed only for an upload that its key and beginning select
- `download` compares the checksum of a store that keeps one. Compare a digest of your own on other stores
- Discard incomplete downloads after an error or interruption
- `list_object_versions` returns versions and delete markers. State the ID of one in the address to read, download, hold or delete it
- Reads require the returned ID to match the requested one. S3 may omit the ID for an unversioned object selected by `null`
- Deleting without an ID in a versioned bucket hides the object and leaves its storage charges

`signed_address` gives a URL to download the object, with the headers to send. Everything else comes from the SDK client `ObjectStorage::s3`.

### [04.1]-[BUCKET_ARCHIVES]

`snapshot_bucket` lists the visible objects, and `BucketSnapshot::capture` reads those of that listing and writes them to a tar file. Writers pause for the listing alone if every listed object has a version of its own, as `BucketSnapshot::is_versioned` tells. Otherwise they wait until the archive is written. Each entry records the source version when available, the bytes and their CRC-64/NVME checksum, content headers, user metadata and supported tags. Earlier versions, delete markers, holds and S3 annotations stay in the source bucket. `omits` is asked for every key. What it selects is neither read nor counted, and a restore into a bucket that has such a key removes it.

In a bucket that keeps versions, the archive holds each object as listed, even when it is replaced or deleted before it is read. Without versions, or for a login that may not read the versioning of the bucket, such an object ends the capture with `BucketError::Changed`, as a restore removes what its archive lacks. Objects wait in the folder for temporary files until the archive has them, so it needs room for as many as are read at once.

`stage_bucket` compares an archive with a bucket and writes nothing. It returns a `BucketRestore`, plain data that you can store or drop. Print it to review each addition, replacement and removal. Call `changes()` for counts and `conditions()` for the provider, what it enforces for each kind of change, and the limits of the ETag comparison. `BucketError::Unsupported(plan)` identifies the operations that block the whole restore before any write.

Adding a missing key requires `If-None-Match: *`. Replacing or removing a visible object requires `If-Match` with its reviewed ETag. The transfer client sends the upload condition on `PutObject` or on `CompleteMultipartUpload` when it finishes a multipart upload.

| [INDEX] | [STORE]                                  | [ADD_AND_REPLACE] | [REMOVE]    |
| :-----: | :--------------------------------------- | :---------------- | :---------- |
|  [01]   | Amazon S3, SeaweedFS and RustFS          | Supported         | Supported   |
|  [02]   | Cloudflare R2                            | Supported         | Unsupported |
|  [03]   | Backblaze B2                             | Recoverable       | Recoverable |
|  [04]   | DigitalOcean Spaces and other S3 servers | Requested         | Requested   |

Use `servers::Server::storage` to identify SeaweedFS or RustFS. Support assumes the [server versions in the placement catalog](../../infrastructure/placement/images.toml) and the service selected at construction. The client does not detect the software behind an endpoint. With `Provider::S3Compatible` or a client supplied through `From`, the server is unknown.

Requested means the client sends the header but the server might ignore it. No restore retries a rejected condition without the header. Recoverable means that no condition is sent. The client reads the object before each change, and what a write or deletion replaces stays as a version. [R2](https://developers.cloudflare.com/r2/api/s3/api/) and [B2](https://www.backblaze.com/docs/cloud-storage-s3-compatible-api) keep no object tags and no website redirects. Archives with them are refused there. An archive with fewer keys than an R2 bucket is refused too, so restore it into an empty bucket.

Pause other writers during a restore, including multipart uploads and changes to tags and holds. Before replacement or removal, the client rereads the revision, including available tags, version ID, modification time, retention and holds. While a hold waits for its event, the date S3 states for it moves with the clock and is not compared. A later edit can leave the ETag unchanged. This includes changes to user metadata, tags, `Content-Type`, `Content-Encoding`, `Content-Disposition`, `Content-Language`, `Cache-Control`, `Expires` and website redirects. The store still applies its lock rules. The final listing compares only keys and ETags.

Pass the saved plan and the same unchanged file to `install_bucket`. It writes missing and changed objects before removing reviewed keys absent from the archive. In versioned buckets a deletion creates a marker and can hide a held version. The result reports object and byte totals. Buckets without versions keep nothing of their former contents, so capture such a bucket first if you may want to go back.

`Server::rehearse` shows that an archive can be restored on a server you run. It restores into a bucket of its own and deletes that bucket, also when the restore fails or `stopped` is ready first, which returns `None`. Give the same bucket name each time, so that a run clears what a killed one left.

Both calls of a restore compare each object in the archive with its CRC-64/NVME checksum. Stores that compare it refuse an upload that differs. Afterwards the checksum the store reports has to be the same. Where a store reports none, both calls download each object whose properties are the same into the folder for temporary files and calculate it there. An upload whose reply was lost counts as restored once the bucket has that object.

After an interruption, retry the same plan to skip completed changes. `plan.covers(&remaining)` rejects a different provider, archive or bucket name, a new operation or a change to a remaining revision. Use the same account and endpoint.

Review a fresh plan after `BucketError::Changed` or `BucketError::Concurrent`. A conditional upload rejected with HTTP 409 or 412 reports a changed key even when the response body is empty. A bodyless 404 while rereading a listed object also reports a change. An explicit `NoSuchBucket` or `NoSuchUpload` during a write returns `BucketError::Transfer`. Inspect the provider error before retrying. `BucketError::kind` says in the words of `std::io::ErrorKind` what a failure asks of you.

## [05]-[SERVERS]

This function starts RustFS in Docker and gives the app `shop` a bucket with its own key. `docker` is the client of your project, from `Docker::project`, and `image` a `PinnedImage` of `zirbana-registry`. The key of the app is yours to choose, and the encryption key is 32 random bytes as Base64.

```toml
[dependencies]
secrecy = "0.10"
zirbana-accounts = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["aws-sdk"] }
zirbana-docker = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-object-storage = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["docker"] }
zirbana-registry = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

```rust
#![feature(default_field_values)]

use std::error::Error;
use std::num::NonZero;

use secrecy::SecretString;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_docker::{ProjectClient, projects::plan};
use zirbana_object_storage::Engine;
use zirbana_object_storage::buckets::BucketSpec;
use zirbana_object_storage::container::{Container, ServerConfig};
use zirbana_object_storage::servers::{Desired, Grant, Management, Server};
use zirbana_registry::PinnedImage;

async fn serve(
    docker: &ProjectClient,
    image: PinnedImage,
    app: AccessKey<'_>,
    encryption_key: &SecretString,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let (engine, name) = (Engine::Rustfs, docker.project.container_name("objects"));
    let config = ServerConfig { engine, encryption_key, volume: Some(name.clone()), .. };
    let container = config.container(&docker.project, "objects", image, NonZero::new(8333))?;
    docker.converge(&plan::Desired { keeps_undeclared: true, ..container.into() }).await?;

    let desired = Desired {
        buckets: [("shop", Management::Create(BucketSpec::default()))].into(),
        users: [("shop", Some(Grant { bucket: "shop", key: app, .. }))].into(),
    };
    Container { docker, name: &name, engine, .. }
        .with_server(Server::LIMIT, async |server| {
            Ok(server.converge(&desired).await?)
        })
        .await
}
```

`ServerConfig::container` describes the whole container: command, settings, credentials, volume and health check. `published` is the port of the host it answers on, at the loopback address alone. With `None`, only the network of the project reaches it, as behind a proxy. Name the port of that proxy in `Container::proxy`.

- `settings` are flags of SeaweedFS or environment variables of RustFS. One that the configuration writes itself is refused by its name
- Variables of RustFS and their `_FILE` form count as one setting
- `volume` names the volume that keeps the data. Without one, the data goes with the container, and SeaweedFS reserves less for each bucket
- `memory_target` is a goal for the runtime of SeaweedFS. RustFS has none and ignores it. `ContainerSpec` limits the container
- `encryption_key` encrypts objects written with SSE-S3. Without it, nobody can read them
- Each container gets a random root password in a private file of its own, which this package never gives out. A new container draws another one

`Container::with_server` signs in with the root login of the container and opens the server for the work you pass. Uploads that you cancel within it end their parts before the connection closes. If the server does not delete them, `with_server` fails and names the upload. When you drop the call, that goes on behind it, and `Docker::finished` waits for it. Await that before the program ends or disconnects from the host.

`Container::encryption_key` reads the encryption key back.

SeaweedFS opens more ports than the one of S3, and those of its filer and volumes ask for no login. Give the container a network that no other program shares.

### [05.1]-[BUCKETS_AND_USERS]

`servers::Server` brings buckets and users to the state you pass, and `Server::connect` opens a server that runs without Docker. `plan` reads the server and changes nothing. It has a `BucketPlan` or a failure for each bucket you list, and a `UserPlan` or a failure for each user. `BucketPlan` has the changes of a bucket, each with its difference and whether it lets the server delete objects, and `UserPlan` has the differences of a user. `apply` carries the plan out and returns what failed for each bucket and user. `converge` does both and returns the first failure. After a failure or an interruption, plan again and apply the rest.

| [INDEX] | [MANAGEMENT] | [BUCKET]                                                                        |
| :-----: | :----------- | :------------------------------------------------------------------------------ |
|  [01]   | `Create`     | Gets these settings, and is made when it is missing                             |
|  [02]   | `Adopt`      | Gets these settings, and is refused when it is missing                          |
|  [03]   | `Relinquish` | Loses public access, expiry and origins of this package. Objects and holds stay |
|  [04]   | Not listed   | Stays as it is. Its users are refused when it is missing                        |

Each user has one bucket and an access key you choose. Users can share a bucket, and `None` in place of a grant ends a user with all its keys.

- `Access::Write` lets a user read, add, replace and delete objects. `Append` leaves out replacement and deletion, and `Read` all changes
- Users who add objects can also list and abort uploads in parts
- `Access::Policy` is a `zirbana_accounts::aws_sdk::policies::Policy` of your own, which also decodes from JSON
- `Access::Revoked` ends the user, and the call returns once the server refuses the key of the grant
- Users with `Write` get `Append` while their bucket is locked, whoever locked it through this package
- `Plan::locked_buckets` names the locked buckets that users of the plan reach
- Object Lock that somebody else set on a bucket keeps its own rule
- Users with `Write` can still hide an object there, and its versions stay. Grant them `Append` to prevent that
- Keys you do not name are deleted once the new one has listed the bucket. Name the old one as `Grant::former` until all programs have switched
- Keys that somebody switched off are deleted and made again with the secret you pass
- Users of a bucket you do not list are refused while the server does not say whether it is locked
- Users of a new bucket are refused while it could not be created with all its settings, and nothing is made for them
- Users you do not name stay, also those that share a bucket or a policy with yours
- `Relinquish` fails while the server does not say whether the bucket is public, expires or admits origins, so nothing of it stays unseen. Repeat it
- Start SeaweedFS with `-s3.allowedOrigins=`, as `ServerConfig` does. By default, it answers pages of every origin at a bucket without `origins`

Call `Server::rotate` with a new key and the ID of the former one to let both work. Call it again without the former ID after clients switch. `Server::remove` ends the users you name, closes their bucket to readers without a login and deletes it with all it holds.

RustFS remembers for up to a minute that it does not know a key. When you delete a key and give it back, clients that used it in between are refused for that long. `apply` and `rotate` wait until the server knows a key, and `apply` waits until it refuses a revoked one. Any other refusal fails at once.

Time limits that you pass to `connect` or `with_server` end each change of a key as a whole, and in `apply` the change of each user. `Server::LIMIT` is 90 seconds, and RustFS needs as many. A server made with `Server::new` takes the operation timeout of its configuration, or `Server::LIMIT` without one.

### [05.2]-[LOCKED_BUCKETS]

`Versions::Locked` holds the versions of a bucket, and takes deletion and tags from its users. A new version can still hide a held one, so each write also has to carry `If-None-Match: *`, which `servers::CREATE_ONLY` names. Both servers then answer 412 for a key that is taken.

- RustFS demands the header. The policy of the user refuses a write without it. Only the last step of a multipart upload needs it
- SeaweedFS cannot demand it, as its policies do not see the header. Put a proxy in front that adds it to every PUT and POST

No user of SeaweedFS may reach the server around that proxy. In front of RustFS, it serves clients that do not send the header.

### [05.3]-[FULL_DISKS]

Both servers stay healthy on a full disk and refuse writes with a general error. SeaweedFS keeps a part of the disk free and can take 30 seconds to answer. RustFS writes until the disk is full.

`ProviderError::kind` is `Other` when the server failed and the request was valid, and `ContainerError::kind` passes it on. Ask `Container::disk_space` then, and show its numbers beside the error. Neither server says how much space it needs.

## [06]-[PERMISSIONS]

- Amazon S3: `s3:CreateBucket`, `s3:TagResource`, `s3:PutBucketOwnershipControls`, `s3:ListBucket` and `s3:DeleteBucketPolicy`
- Amazon S3, settings: `Get` and `Put` of the bucket's tags, of its access block and of each setting you state
- Amazon S3, `empty`: `s3:GetBucketVersioning`, `s3:ListBucketVersions`, `s3:GetObject`, `s3:DeleteObject` and `s3:DeleteObjectVersion`
- Amazon S3, unfinished uploads: `s3:ListBucketMultipartUploads`, `s3:ListMultipartUploadParts` and `s3:AbortMultipartUpload`
- Amazon S3, lock: `s3:ListBucketVersions`, `s3:ListBucketMultipartUploads`, `s3:GetObjectRetention` and `s3:PutObjectRetention`
- R2: API token with `Workers R2 Storage Write`, and access key with `Admin Read & Write`
- B2: key for all buckets with `listBuckets` and `writeBuckets`
- B2, lock: `readBucketRetentions`, `writeBucketRetentions`, `listFiles`, `readFileRetentions` and `writeFileRetentions`
