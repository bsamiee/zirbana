# [OBJECT_STORAGE]

`zirbana-object-storage` manages buckets and their objects on Amazon S3, Cloudflare R2, DigitalOcean Spaces, Backblaze B2 and other S3-compatible stores.

## [01]-[USE]

```rust
use core::num::NonZero;

use uuid::Uuid;
use zirbana_accounts::{Lookup, ProviderError, Recorded, Refusal, Supplier};
use zirbana_object_storage::buckets::{Bucket, BucketSpec};

pub async fn uploads(buckets: &dyn Supplier<Bucket>, owner: Uuid) -> Result<(), ProviderError> {
    let spec = BucketSpec { public: true, expiration_days: NonZero::new(30), ..BucketSpec::default() };
    buckets.create(("shop-uploads", spec), owner).await?;
    let found = buckets.read(Lookup::Id("shop-uploads")).await?.ok_or_else(|| buckets.provider().refuse("shop-uploads", Refusal::Absent))?;
    let held = Recorded { identity: found.identity, owner: Some(owner) };
    buckets.change(&held, &spec, Uuid::new_v4()).await.map(drop)
}
```

## [02]-[STORES]

Each store is a `Supplier<Bucket>` of [`zirbana-accounts`](../../cloud/accounts/README.md): `discover`, `read`, `create`, `made`, `adopt`, `change` and `remove`. `ObjectStorage` covers stores that S3 calls manage. R2 and B2 have suppliers of their own, with their object operations in the field `storage`.

| [INDEX] | [STORE]         | [SUPPLIER]                     | [OWNER]     | [PUBLIC]        | [LOCK]      |
| :-----: | :-------------- | :----------------------------- | :---------- | :-------------- | :---------- |
|  [01]   | Amazon S3       | `ObjectStorage::aws`           | Tag         | Bucket policy   | Object Lock |
|  [02]   | Cloudflare R2   | `buckets::cloudflare::Buckets` | None        | `r2.dev` domain | Bucket lock |
|  [03]   | Spaces          | `ObjectStorage::digitalocean`  | None        | Bucket policy   | None        |
|  [04]   | Backblaze B2    | `buckets::backblaze::Buckets`  | Bucket info | Bucket type     | Object Lock |
|  [05]   | Other S3 stores | `ObjectStorage::compatible`    | None        | Bucket policy   | Object Lock |

- `cloudflare::Buckets` joins `ObjectStorage::cloudflare` with a Cloudflare client and account ID, and `backblaze::Buckets::open` takes one application key
- `made` finds a bucket by its name after a lost answer. A store without an owner mark cannot tell who made it, so look at the bucket and adopt it
- `change` keeps policy statements, lifecycle rules and locks of others, and refuses a statement that already decides anonymous access
- `Bucket` holds each setting as a `Result`. `unread` lists settings the store refused to show, and a change that needs one is refused
- Settings a store lacks refuse only the request that needs them
- Turning `public` on opens the public access block of the bucket, and turning it off closes the block again
- Unlocking ends the default retention `append_only` set and removes replaced versions a day after their hold ends. A lock of others stays
- `append_only` locks all versions until they expire, for at most 36,500 days. Existing versions take the same deadline
- Expiry also removes replaced versions and aborts unfinished multipart uploads
- Object Lock protects versions. A newer version or delete marker can still hide an object

## [03]-[OBJECTS]

- `list_objects`, `head_object` and `delete_objects` work on every store. Deletion goes one by one where a store has no batches
- `presign_download` and `presign_upload` return signed requests
- Feature `transfers` adds `upload`, `download` and `abort_uploads` for large files
- `Upload::create_only` keeps an existing object, and `Upload::retain_until` locks the new version until that time

## [04]-[SEAWEEDFS]

Feature `seaweedfs` declares buckets with a user and access key each on a SeaweedFS server. `Server::observe` reads them, `Tenant::plan` compares one with its `BucketSpec` and `Server::apply` runs the changes of each tenant in their order, and tenants at the same time. A `Tenancy` names the user and the bucket, which can differ. A `Grant` with `is_read` gives the user its key and policy, and leaves the settings of the bucket alone. `append_only` also removes delete access from the user.
