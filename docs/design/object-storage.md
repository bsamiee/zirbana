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

Configure an S3 client with the generated endpoint, bucket, region, credentials, `forcePathStyle` and `requestChecksumCalculation`. The endpoint speaks HTTP on its machine and across the environment's private paths. A [route](routes.md) cannot target a bucket. Even a presigned URL needs a reachable endpoint. Serve objects and accept uploads through an app process for outside clients.

[Object storage](../../crates/storage/object-storage/README.md) manages S3, R2, Spaces and B2 buckets without a deployment. `Supplier<Bucket>` reports unread settings separately. `tenants::Server` manages users and keys on SeaweedFS and RustFS. After partial failure, read the server again and apply the remaining changes.

## [01]-[OPTIONS]

Apps can list, read and write objects in their buckets. Changing bucket settings requires the administrator. [`existing`](definition.md#031-databases_and_buckets) leaves settings with the owner. Use `adopt` to manage the bucket.

`public` lets anyone who reaches the endpoint read an object by its key. Anonymous clients cannot list keys. Plans report that a public bucket has no public route.

`expire` sets a maximum age in whole days, including objects written before the rule. Plans show `data: deleted` when adding or shortening expiry or removing `lock`. [Protection](definition.md#022-protection) leaves expiry in effect. Expiry rules also schedule cleanup of multipart uploads unfinished for seven days.

`origins` lists exact browser origins, for example `['https://shop.example.com']`. Supply scheme, host and any nondefault port. Wildcards are refused.

- Listed origins can send GET, HEAD, PUT, POST and DELETE with any header and read the `ETag` used to complete multipart uploads
- Cross-origin requests need a reachable endpoint and object access through a signature or public policy

`lock` protects a visible key and retains its versions. The proxy adds `If-None-Match: *` to PUT and POST requests. Replacing a visible object returns 412. The app key loses deletion and tag access. Governance retention holds each version from its write time for `expire`. The maximum and the default without expiry are 36,500 days.

- Expiry hides the current object and frees its key. The hidden version becomes eligible for deletion after the same interval and any hold
- Enabling `lock` covers existing versions. An earlier open multipart upload blocks completion until the app finishes or aborts it
- Extending retention lengthens existing holds. Shortening it leaves existing holds in place
- Disabling `lock` restores replacement and deletion. Replaced versions qualify for deletion after a day and any remaining hold

Server administrators can bypass governance retention. Root can remove the volume.

## [02]-[REMOVAL]

[Local sessions](development.md#02-what_stays) leave buckets and credentials with the checkout. If deployment state is lost, [recover access](backup-and-movement.md#051-databases) from the surviving server.

In a named environment, a complete `apply` stops an unused server and keeps its volume. On a shared server it removes an undeclared bucket's access key and managed rules for public reads, expiry and origins. Objects and holds stay. When one app leaves a named bucket, [rotate the shared key](security.md#041-rotation) to end access through the former key.

After removing the request, preview deletion with `zirbana destroy production --delete app:shop/bucket:documents`. Select a named bucket by its own address, here `bucket:media`. Add `--apply` to delete the bucket, including held versions and unfinished uploads. Deleting the last bucket on a retired server can remove its implicit volume. Delete a declared volume separately.

Bucket archives copy visible objects, their content headers, metadata and supported tags. They record a digest of each object's bytes and its source version ID when available. Older versions, delete markers and holds stay outside the archive.

[Select an archive](backup-and-movement.md#03-failure_and_retention) and run `zirbana backup test production --resource bucket:media --archive "$ARCHIVE"`. [Rehearsal](backup-and-movement.md#04-test) needs space for a temporary bucket on the same server. Omit `--archive` for the latest copy. This skips copies of former contents saved during recovery.

Pause writers during capture and recovery, including multipart uploads and tag updates. A tag or metadata change can leave the ETag unchanged. Preview recovery with [`backup restore --resource`](backup-and-movement.md#053-volumes_and_buckets). Recovery adds missing keys, replaces changed objects and removes keys absent from the archive. An interrupted restore can resume while the remaining operations and object revisions still match the plan.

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

[S3 Object Lock](https://docs.aws.amazon.com/AmazonS3/latest/userguide/object-lock.html) lets a new version or delete marker hide a held version. App policies must also require conditional writes and deny deletion. [R2 bucket locks](https://developers.cloudflare.com/r2/buckets/bucket-locks/) prevent both changes. Concurrent uploads through the B2 adapter can replace each other.
