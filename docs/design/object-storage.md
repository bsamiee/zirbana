# [OBJECT_STORAGE]

`bucket()` gives an app a bucket with the S3 API. SeaweedFS serves it by default. Set `selfHosted: ['rustfs']` in an environment or in `local(...)` to use RustFS.

```ts
import { app, bucket, node } from 'zirbana';

export const shop = app('shop', node('./web'), {
    resources: { documents: bucket({ expire: '30d' }), media: bucket('media', { lock: true }) },
});
```

Resource `documents` belongs to `shop`. An [instance](../SHAPE.md#012-environments) can place distinct buckets on one server with separate keys. Apps that request the named bucket `media` share one access key and must agree on its options. Each app can replace or delete what another wrote unless `lock` prevents it.

Each server keeps one copy on one machine. Its buckets share the disk without per-bucket quotas. A full or lost disk affects every bucket there. Set `volume` on the instance to choose a [declared volume](machines.md#051-volumes).

Servers without room stay healthy and refuse writes. Plans show the size and free space of the disk of each running server. When a server fails a valid request, the message names its container and the same numbers.

Plans and drift compare the buckets and users of a running server with the definition. A setting or key that somebody changed by hand is named, and the next `apply` restores it.

Configure an S3 client with the generated endpoint, bucket, region, credentials, `forcePathStyle` and `requestChecksumCalculation`. The endpoint speaks HTTP on its machine. Across [private paths](networks.md) that a mesh does not encrypt, the same host and port answer over TLS with a certificate of the environment, and apps get an `https` endpoint. A presigned URL is valid at both, as host and port stay the same. A [route](routes.md) cannot target a bucket. Even a presigned URL needs a reachable endpoint. Serve objects and accept uploads through an app process for outside clients.

[Object storage](../../crates/storage/object-storage/README.md) manages S3, R2, Spaces and B2 buckets without a deployment. `Supplier<Bucket>` reports unread settings separately. `container::ServerConfig` describes a SeaweedFS or RustFS container, and `servers::Server` manages its buckets, users and keys. The engine decides which instance runs, where, and for which apps. After partial failure, read the server again and apply the remaining changes.

## [01]-[OPTIONS]

Apps can list, read and write objects in their buckets. Changing bucket settings requires the administrator. [`existing`](definition.md#031-databases_and_buckets) leaves settings with the owner. Use `adopt` to manage the bucket.

Apps can share a bucket. A named bucket has one key for all apps that request it. With `existing`, an app gets a key of its own to the bucket of another app, also when one `apply` makes both.

- Plans refuse a second `adopt` of a bucket on the same server, and name both apps
- Settings of a bucket follow the app that owns it. Its `lock` binds every other app there, and stays when the owner leaves
- S3 Object Lock that an administrator set by hand keeps versions alone
- Apps with `existing` can hide an object there, unless their own request has `lock`
- `destroy --delete` keeps a bucket that another app of the environment uses, and names that app
- Users an administrator made on the server by hand keep their access. `adopt` ends the keys of the user named after the bucket, and the plan says so

To hand a bucket over, state it as `existing` in the former app and apply. Then `adopt` it in the next one, which gets a new key. In between, the bucket keeps its settings.

`public` lets anyone who reaches the endpoint read an object by its key. Anonymous clients cannot list keys. Public ACLs that somebody set on an adopted bucket or its objects no longer count, and a bucket without `public` refuses policies that would open it. Plans report that a public bucket has no public route.

`expire` sets a maximum age in whole days, including objects written before the rule. Plans show `data: deleted` when adding or shortening expiry or removing `lock`. [Protection](definition.md#022-protection) leaves expiry in effect.

Multipart uploads that stay unfinished for seven days end in every bucket that the engine makes, and their parts are deleted. An adopted bucket gets that with `expire` alone, and otherwise keeps its own rules. Plans show `unfinishedUploadDays` where the rule is missing.

`origins` lists exact browser origins, for example `['https://shop.example.com']`. Supply scheme, host and any nondefault port. Wildcards are refused.

- Listed origins can send GET, HEAD, PUT, POST and DELETE with any header and read the `ETag` used to complete multipart uploads
- Cross-origin requests need a reachable endpoint and object access through a signature or public policy

`lock` protects a visible key and retains its versions. The proxy adds `If-None-Match: *` to PUT and POST requests, so apps need not send it. Replacing a visible object returns 412. [RustFS](../../crates/storage/object-storage/README.md#052-locked_buckets) also refuses a write without the header. SeaweedFS relies on the proxy. The app key loses deletion and tag access. Governance retention holds each version from its write time for `expire`. The maximum and the default without expiry are 36,500 days.

- Expiry hides the current object and frees its key. The hidden version becomes eligible for deletion after the same interval and any hold
- Enabling `lock` covers existing versions. An earlier open multipart upload blocks completion until the app finishes or aborts it
- Extending retention lengthens existing holds. Shortening it leaves existing holds in place
- Disabling `lock` restores replacement and deletion. Replaced versions qualify for deletion after a day and any remaining hold

Server administrators can bypass governance retention. Root can remove the volume.

## [02]-[BUCKET_DATA]

### [02.1]-[ARCHIVES]

Bucket archives copy visible objects, their content headers, user metadata and supported tags. Each entry records a CRC-64/NVME checksum of the bytes and the source version ID when available. Earlier versions, delete markers, holds and unfinished multipart uploads stay outside the archive.

[Select an archive](backup-and-movement.md#03-failure_and_retention) and [rehearse recovery](backup-and-movement.md#04-test) with `zirbana backup test production bucket:media "$ARCHIVE"`.

### [02.2]-[RESTORE_CONDITIONS]

Pause independent writers while a capture lists the bucket, or until it ends if the bucket keeps no versions, and during the whole recovery. Include clients that complete multipart uploads or edit tags, retention or holds. A listing can mix writes from different times. No transaction spans the bucket.

Captures read the objects of their listing. A bucket with `lock` keeps versions, so an object replaced or deleted after the listing is read as it was. In other buckets, a backup fails with the name of such an object.

Preview [recovery](backup-and-movement.md#053-volumes_and_buckets) with `zirbana backup restore production bucket:media "$ARCHIVE"`. Review the keys and conditions for the destination server before applying. Plans report the conditions as `supported` for the [catalog versions](../../crates/infrastructure/placement/images.toml) of SeaweedFS and RustFS. Recovery derives support from the selected software without probing the endpoint.

| [INDEX] | [CHANGE]                          | [REQUEST]                                | [CONDITION]                       |
| :-----: | :-------------------------------- | :--------------------------------------- | :-------------------------------- |
|  [01]   | Add a missing key                 | `PutObject` or `CompleteMultipartUpload` | `If-None-Match: *`                |
|  [02]   | Replace a changed object          | `PutObject` or `CompleteMultipartUpload` | `If-Match` with the reviewed ETag |
|  [03]   | Remove a key absent from the copy | `DeleteObject`                           | `If-Match` with the reviewed ETag |

With `--json`, the preview and the completed result hold the report under `value`. Read `bucket.operations` there for the reviewed changes by key and `bucket.conditions` for the destination `provider` and what it enforces. The archive location has no effect on these conditions. In a combined restore, each bucket appears under `resources[].bucket`.

Each of `add`, `replace` and `remove` is `supported`, `requested`, `recoverable` or `unsupported` for the condition in the table, or `null` when the restore has no such change. Multipart uploads send the condition at completion. `If-Match` compares the visible object's ETag with `replace.current.etag` or `remove.etag` in the operation for that key.

Before replacement or removal, recovery rereads the visible revision, including properties and any holds the server reports. For these operations, `etagOmissions` lists properties outside the ETag comparison for the selected server. The list is empty for additions alone. On SeaweedFS and RustFS it can include the following properties.

- Version ID, modification time, user metadata and object tags
- Retention and legal holds
- `Content-Type`, `Content-Encoding`, `Content-Disposition`, `Content-Language`, `Cache-Control`, `Expires` and website redirects

Recovery can overwrite or hide a change made after that read if the ETag still matches. In a versioned bucket, a delete marker can hide even a held version. Recovery sends the checksum of the archived bytes with each upload, which SeaweedFS and RustFS compare, and then reads checksum and properties of the stored object. When the archive lacks tag information, replacement reuses the tags it could read from the destination. The final listing compares only keys and ETags.

Use the [object storage library](../../crates/storage/object-storage/README.md#041-bucket_archives) for other stores. An `unsupported` condition blocks the restore before any write. For `requested`, the client sends the header but the server might ignore it. For `recoverable`, as at Backblaze B2, it sends none, and the store keeps what a change replaces as a version. Only Amazon S3 and generic S3-compatible plans include event holds in `etagOmissions`.

### [02.3]-[REMOVAL]

[Local sessions](development.md#02-what_stays) leave buckets and credentials with the checkout. If deployment state is lost, [recover access](backup-and-movement.md#051-databases) from the surviving server.

In a named environment, a complete `apply` stops an unused server and keeps its volume. On a shared server it removes an undeclared bucket's access key and managed rules for public reads, expiry and origins. Objects and holds stay. When one app leaves a named bucket, [rotate the shared key](security.md#041-rotation) to end access through the former key.

After removing the request, preview deletion with `zirbana destroy production --delete app:shop/bucket:documents`. Select a named bucket by its own address, here `bucket:media`. Add `--apply` to delete the bucket, including held versions and unfinished uploads. Deleting the last bucket on a retired server can remove its implicit volume. Delete a declared volume separately.

Changing the engine or machine requires a [data move](backup-and-movement.md#06-moves). Export objects encrypted with SeaweedFS's former `WEED_S3_SSE_KEK` through the earlier server before replacing it. The new `WEED_S3_SSE_KEY` cannot decrypt them.

## [03]-[NOT_BUILT]

Definitions accept `aws.objectStorage`, `cloudflare.objectStorage` and `digitalocean.spaces`. Deployment withholds apps that need them. Ordering, adoption, grants and removal need a recorded bucket identity at the supplier.

- Give each consumer a separate grant so one app can leave a shared bucket without changing every other app's key
- Serve public reads through a proxy with its own key. Preserve the public hostname across moves and the signed hostname on requests
- Sign direct uploads by object and expiry. Keep the upload ID and completed parts so clients can resume after disconnection
- Refuse `lock` when the supplier cannot prevent replacement or deletion of a visible object
- Copy metadata, versions, delete markers and holds. Record new version IDs and refuse a move that would lose history or shorten a hold
- Compare checksums of the bytes. Equal ETags or sizes cannot establish equal content
- At cutover, finish or abort multipart uploads and stop writes through former keys and presigned URLs
- Give apps the certificate authority of their store, as the [library](../../crates/storage/object-storage/README.md#02-stores) takes one
- Until then, clients refuse a store with a private authority that their image does not trust

[S3 Object Lock](https://docs.aws.amazon.com/AmazonS3/latest/userguide/object-lock.html) lets a new version or delete marker hide a held version. App policies must also require conditional writes and deny deletion. [R2 bucket locks](https://developers.cloudflare.com/r2/buckets/bucket-locks/) prevent both changes. Concurrent uploads through the B2 adapter can replace each other.
