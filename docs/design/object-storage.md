# [OBJECT_STORAGE]

`bucket()` gives an app a bucket with the S3 API. SeaweedFS or RustFS serves it on one of your machines, and `selfHosted: ['rustfs']` chooses RustFS. Both keep one copy of each object in a Docker volume, so a lost disk loses the bucket. [Backups](backup-and-movement.md) leave buckets out. [Hosted buckets](../SHAPE.md#02-unsupported_choices) are unavailable.

```ts
import { app, bucket, node } from 'zirbana';

export const shop = app('shop', node('./web'), { resources: { documents: bucket({ expire: '30d' }), media: bucket('media', { lock: true }) } });
```

Apps that request the same bucket receive the same access key. Each of them can replace and delete what another one wrote, unless the bucket is locked.

Its endpoint speaks plain HTTP and answers inside the environment: to containers and programs of its machine, and to other machines over their private path. No [route](routes.md) can target a bucket, so a browser outside the environment reaches neither a public object nor a presigned URL. Serve objects and accept uploads through a process of your app.

No option limits the size of a bucket, which shares the disk of its machine with every other service there.

## [01]-[OPTIONS]

Apps cannot change the settings of a bucket with their key.

`public` lets anyone who reaches the endpoint read an object by its key, and nobody list them. That is nobody on the internet, and `plan` says so with a note for each public bucket.

`expire` deletes each object that many whole days after it was written, objects that exist already included. Adding or shortening it therefore deletes older objects after the `apply`. The plan then says `data: deleted`, and also when `lock` leaves the bucket. Uploads in parts that stay unfinished for seven days go as well.

`origins` lists the web origins whose pages the bucket answers, such as `['https://shop.example.com']`. Without it, the bucket answers no page of another origin.

- Pages of a listed origin may send GET, HEAD, PUT, POST and DELETE with any header, and read `ETag`, which an upload in parts needs
- State each origin as the browser sends it: scheme, host, and the port unless it is the default one. Patterns with `*` are refused
- Origins give nobody access. A page still needs a presigned URL or a public object
- Only a browser that reaches the endpoint gains by them, as with `up` on your own computer

`lock` keeps an app from replacing an object (status 412) or deleting it (403), and from reading or writing object tags. Each object is held for `expire` from the time it was written, or for 36,500 days without `expire`. State `expire` beside `lock` if you ever want that disk space back.

- With both, an object leaves the listing at that age, and its key is free again. Its content leaves the disk after the same time again
- Locking a bucket with objects gives them the same hold
- Uploads in parts that began before the lock would escape it, so `apply` fails until the app has finished or aborted them
- Raising `expire` extends present holds, and lowering it leaves them as they are
- Unlocking lets the app replace and delete again. Holds stay until their end, and replaced content leaves the disk a day later

Locks protect against the app and not against an operator. Whoever has the administrator key of the server or root on its machine can delete the data, and so can `destroy --delete`.

## [02]-[REMOVAL]

Buckets outlast their declaration. The next `apply` stops a server that no declaration uses and keeps its volume. On an `instance` that other apps still use, it deletes the access key, ends public reads and removes the `expire` rule and the `origins`. Objects and holds stay.

`zirbana destroy production --apply --delete app:shop/bucket:documents` deletes the data:
- When nothing else is on the server, the whole volume goes, locked objects included
- When the server holds other data, the bucket goes with every object, version and unfinished upload in it, and the rest stays
- Neither a lock nor its remaining days prevent that. The plan of `destroy` names the bucket and says that locked objects go too

## [03]-[NOT_BUILT]

- `lock` means at every supplier that nobody replaces or deletes the visible object
- Object Lock of S3 protects a version alone, as a newer version or delete marker can hide it. The app's policy also has to demand conditional writes
- Backblaze B2 judges no conditional write, so it cannot serve a locked bucket. Bucket locks of Cloudflare R2 prevent both changes
- Public objects are to be served through a route, and the proxy reads them with a key of its own. Their address then survives a change of supplier
- Moves copy versions, delete markers, metadata and holds, and are refused where the target cannot represent one of them
- Moves compare checksums. Equal ETags or sizes do not prove equal content
- Before the switch, a move also ends open uploads and presigned URLs, which would still write to the old bucket
