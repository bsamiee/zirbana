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

| [INDEX] | [STORE]         | [SUPPLIER]                     | [OWNER]     | [PUBLIC]                  | [LOCK]      |
| :-----: | :-------------- | :----------------------------- | :---------- | :------------------------ | :---------- |
|  [01]   | Amazon S3       | `ObjectStorage::aws`           | Tag         | Bucket policy             | Object Lock |
|  [02]   | Cloudflare R2   | `buckets::cloudflare::Buckets` | None        | `r2.dev` or custom domain | Bucket lock |
|  [03]   | Spaces          | `ObjectStorage::digitalocean`  | None        | Bucket policy             | None        |
|  [04]   | Backblaze B2    | `buckets::backblaze::Buckets`  | Bucket info | Bucket type               | Object Lock |
|  [05]   | Other S3 stores | `ObjectStorage::compatible`    | None        | Bucket policy             | Object Lock |

- `cloudflare::Buckets::new` takes a client, the account ID, a `Jurisdiction` and an access key. `cloudflare::Buckets::at` reads the account and the jurisdiction from an R2 endpoint. `ObjectStorage::cloudflare` moves objects and cannot tell who reads a bucket, so a comparison through it is refused. `backblaze::Buckets::open` takes one application key
- `configured` changes timeouts, retries, checksums or the HTTP client of any store
- `made` finds a bucket by its name after a lost answer. A store without an owner mark cannot tell who made it, so look at the bucket and adopt it
- `Bucket` holds each setting as a `Result`. `unresolved` lists what the store refused to show, and only a change that needs such a setting is refused
- Settings a store lacks refuse only the request that needs them

### [02.1]-[CHANGES]

`Bucket::changes` lists what differs from a `BucketSpec`, and `change_bucket` merges one change into the live setting. It writes directly after reading, so statements, rules and tags that others set before stay. It then reads once more, and writes again when another writer took its part out.

S3 and R2 have no conditional write for these settings, so writers at the same moment can lose a part:
- What another writer adds between the reading and the write is gone, and `change_bucket` reports success
- When another writer read before the write and writes after the last reading, the part of `change_bucket` is gone until the next `change`

B2 refuses a write over a newer revision, so both parts stay there.

- When a statement of others already decides anonymous access, `public` is refused
- Custom domains of R2 keep a bucket public, so the plan refuses a private one until they are disabled
- Turning `public` on opens the public access block of the bucket, and turning it off closes the block before the policy goes
- `append_only` holds all versions until they expire, for at most 36,500 days, or 3,000 on B2. Existing versions get the same hold
- Uploads that began before the lock escape it. The change holds all versions, names the key and is complete once a run finds no such upload
- Unlocking ends the default retention `append_only` set and removes replaced versions a day after their hold ends. A lock of others stays
- Expiry also removes replaced versions and aborts unfinished multipart uploads
- Expiry rules of others stay, and the shortest one applies. B2 rules have no name, so the bucket info records which one is ours
- Once one change of a list took effect, every later failure is unconfirmed
- Object Lock protects versions. A newer version or delete marker can still hide an object

## [03]-[OBJECTS]

- `list_objects` streams the objects under a prefix, and `head_object` reads one
- `delete_object` deletes one object or version, and an object that is gone is no failure
- `Refusal::State` marks an object that a lock rule of R2 keeps. Other stores answer 403 for a held version, so read its hold with `head_object`
- `retain_until` holds one version until a time. It extends a shorter hold and keeps a longer one
- `s3` returns the client of the SDK for every other call, such as signed requests

Feature `transfers` adds `upload`, `download` and `abort_uploads` for large files.

- `Upload::create_only` sends nothing when an object holds the key and returns `Uploaded::Held`
- B2 judges no conditional write, so uploads of one key at the same moment can both be stored there
- `Upload::lock` holds the new version until a time, in governance or compliance mode
- `abort_uploads` selects unfinished uploads by key and by the moment the last part arrived, and `list_uploads` streams them
- Cancelling `upload` leaves its parts in the bucket until `abort_uploads` or an expiry rule removes them

## [04]-[SEAWEEDFS]

Feature `seaweedfs` declares buckets with a user and an access key each on a SeaweedFS server. `Server::observe` reads them, `Tenant::plan` compares one with its `Grant`, and `Server::apply` runs the changes of each tenant in order and returns those that stopped.

- `Tenancy` names the user and the bucket, which can differ
- When the key changes, the old one goes after the new one has listed the bucket. `Grant::former` keeps the old key until its consumers have switched
- `Grant::is_read` gives the user its key and policy, and leaves the settings of the bucket alone
- `append_only` also removes delete access from the user
- Without a grant, the user and its keys go and the bucket stays
- `healthcheck` returns the command that asks a server from inside its container
