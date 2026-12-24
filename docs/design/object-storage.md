# [OBJECT_STORAGE]

`bucket({ public, expire, lock })` supplies an S3 endpoint, bucket name, region, addressing style and scoped app credentials. A deployable store includes an object interface, independent control of its bucket and an explicit retention policy.

Read the generated bucket connection in the app and pass its fields to the S3 client the app already uses. The [object storage package](../../crates/storage/object-storage/README.md) provides S3 reads, transfers, bucket operations and SeaweedFS tenancy. Machines serve `bucket()` from SeaweedFS. Hosted buckets, public routes, immutable keys and live moves follow the target contract below.

## [01]-[REQUEST]

| [INDEX] | [OPTION] | [DEFAULT] | [EFFECT]                                                                    |
| :-----: | :------- | :-------- | :-------------------------------------------------------------------------- |
|  [01]   | `public` | `false`   | Public object reads, scoped list and write access                           |
|  [02]   | `expire` | Unset     | Makes objects eligible for lifecycle expiration at the declared age         |
|  [03]   | `lock`   | `false`   | Deny app overwrites and deletes while the lock is active                    |
|  [04]   | `cors`   | Planned   | Declare browser origins, methods and headers independently of object access |

App environments choose a supplier independently of state and backups. A named bucket shared by apps has one agreed policy and separate credentials for each app. A binding named `documents` supplies variables under `ZIRBANA_DOCUMENTS_`, including `ENDPOINT`, `BUCKET`, `REGION`, `ACCESS_KEY_ID`, `SECRET_ACCESS_KEY`, `TLS`, `FORCE_PATH_STYLE` and `REQUEST_CHECKSUM_CALCULATION`. Rotation stages a successor, records its scoped access and retires the previous credential after consumers switch.

## [02]-[OBJECT_OPERATIONS]

- Read, write, inspect, list and delete by key. Large writes use multipart upload, with a tracked upload ID and an expiration policy for unused parts
- Evaluate conditions atomically on final writes, including multipart completion
- Resolve ambiguous write replies from observed versions and operation evidence before repeating
- Use short-lived presigned PUTs or signed part requests for browser uploads. Clients send headers and checksums required by the signature
- Expose native version IDs, tags, legal holds and form uploads where supported. Place required extensions only on compatible suppliers
- Treat ETags as opaque conditional tokens and supply separate content-integrity evidence

See endpoint signing requirements for browser uploads. [S3 presigned URLs](https://docs.aws.amazon.com/AmazonS3/latest/userguide/using-presigned-url.html)

S3 and R2 document conditional writes on object put and multipart completion. A gateway maps conditions to the native target version or generation and must preserve atomicity at commit. Listing or reading immediately before a write cannot substitute for a conditional operation. [S3 conditional writes](https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-writes.html) · [R2 conditional operations](https://developers.cloudflare.com/r2/api/s3/conditional-operations/)

## [03]-[SUPPLIERS_AND_LOCKS]

| [INDEX] | [SUPPLIER]                       | [CAPABILITY_BASIS]                                     |
| :-----: | :------------------------------- | :----------------------------------------------------- |
|  [01]   | SeaweedFS, RustFS, Garage        | S3 features of the pinned build and selected topology  |
|  [02]   | Amazon S3, Cloudflare R2, Spaces | Native S3 subset, policy and account or region scope   |
|  [03]   | Backblaze B2                     | S3 API, with Object Lock for retained versions         |
|  [04]   | Google Cloud Storage             | S3 gateway over generation preconditions and retention |
|  [05]   | Azure Blob Storage               | S3 gateway over native conditions and immutability     |
|  [06]   | Other S3-compatible stores       | Declared endpoint and observed operation capabilities  |

On SeaweedFS the app endpoint requires conditional writes for locked buckets. The app key cannot delete. The native governance rule protects each version from its write time for the declared lifetime, up to 36,500 days. Omitting `expire` uses that maximum. Enabling or extending the rule includes existing versions. Complete or abort outstanding multipart uploads before finishing that change. Unlocking leaves existing holds in force.

Object Lock protects a version even when a newer version or delete marker changes the visible key. Apply native key policy or a gateway that owns all app writes to protect the visible key from replacement or deletion. R2 bucket locks prevent both types of key mutation while active. B2 offers version retention through Object Lock. Current remote state requires atomic conditional writes and refuses B2 on that basis. [S3 Object Lock](https://docs.aws.amazon.com/AmazonS3/latest/userguide/object-lock.html) · [R2 bucket locks](https://developers.cloudflare.com/r2/buckets/bucket-locks/) · [B2 Object Lock](https://www.backblaze.com/docs/en/cloud-storage-enable-object-lock-with-the-s3-compatible-api)

Plan retention from native mode, effective scope and expiration. A default changed today can affect only later writes. Record which existing versions must receive their own protection. A supplier that can express a fixed date alone cannot implement an indefinite hold. Expiration cannot remove a locked object early. A change to the lock or lifecycle policy states its effect on existing data, native expiry and removability. [Cloud Storage preconditions](https://docs.cloud.google.com/storage/docs/request-preconditions) · [Azure Blob immutability](https://learn.microsoft.com/en-us/azure/storage/blobs/immutable-storage-overview)

## [04]-[PUBLIC_AND_PRIVATE_ACCESS]

Object routes keep their declared public names through storage moves. The ingress or edge can use a private origin with a scoped read identity. A supplier's own custom domain is eligible when it preserves route semantics. Signed downloads and playback grants follow [route policies](routes.md). Shared stores keep bucket administration, app access, edge reads and retention bypass credentials in separate scopes.

Self-hosted storage begins with an owned data identity and access configuration. Placement derives replication, volume growth and available disk from the selected implementation. Readiness covers the bucket interface used by the app. A degraded topology reports its actual read and write availability. Changing the disk or erasure layout can require a data move.

## [05]-[MOVEMENT_AND_REMOVAL]

Discover the source versions, delete markers, legal holds, checksums, metadata, lifecycle and active uploads required by the request. Copy a consistent snapshot or inventory with a change feed, recording destination versions and per-object results. Preserve content headers and custom metadata, and map native version identities in the manifest where the destination issues new ones. A provider ETag or matching sizes alone cannot prove equal content. Enforce destination upload sizing and part limits before the final write pause.

Follow writes and deletions until the source is fenced. Include active uploads and existing signed write grants in the fence. Bring the destination to the final source position, compare required state and switch app and route bindings. Refuse a required metadata or retention guarantee the destination cannot represent. Preserve the original under the [movement contract](backup-and-movement.md). Removing the request revokes the owned app keys and retains bucket data until a separate retirement.
