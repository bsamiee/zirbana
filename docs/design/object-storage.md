# [OBJECT_STORAGE]

`bucket()` gives an app a bucket with the S3 API. SeaweedFS serves it on one of your machines and keeps one copy of each object in a Docker volume, so a lost disk loses the bucket. [Backups](backup-and-movement.md) leave buckets out. [Hosted buckets](../SHAPE.md#02-unsupported_choices) are unavailable.

```ts
import { app, bucket, node } from 'zirbana';

export const shop = app('shop', node('./web'), { resources: { documents: bucket({ expire: '30d' }), media: bucket('media', { lock: true }) } });
```

Pass every field of the generated `getDocuments()` to your S3 client, including path style and checksum mode. The variables start with `ZIRBANA_DOCUMENTS_`, such as `ZIRBANA_DOCUMENTS_BUCKET`.

- Buckets without a name belong to their app
- Apps that request the same name share one bucket, state the same options and receive the same access key
- Any app with that key can replace and delete what another one wrote, unless the bucket is locked

Its endpoint speaks plain HTTP and answers inside the environment: to containers and programs of its machine, and to other machines over their private path. No [route](routes.md) can target a bucket, so a browser reaches neither a public object nor a presigned URL. Serve objects and accept uploads through a process of your app.

## [01]-[ACCESS]

| [INDEX] | [ACTION]                  | [APP_KEY] | [LOCKED_BUCKET] | [WITHOUT_KEY]      |
| :-----: | :------------------------ | :-------- | :-------------- | :----------------- |
|  [01]   | Read an object            | Yes       | Yes             | If `public` is set |
|  [02]   | List objects              | Yes       | Yes             | No                 |
|  [03]   | Create an object          | Yes       | Yes             | No                 |
|  [04]   | Replace an object         | Yes       | No, status 412  | No                 |
|  [05]   | Delete an object          | Yes       | No, status 403  | No                 |
|  [06]   | Read or write object tags | Yes       | No              | No                 |
|  [07]   | Change bucket settings    | No        | No              | No                 |

## [02]-[OPTIONS]

Options take effect on the running server with the next `apply`, without a restart. Lifecycle rules that somebody else set on the bucket stay.

`public` lets anyone who reaches the endpoint read an object by its key. That is nobody on the internet, and `plan` says so with a note for each public bucket. Taking it out makes every object private again.

`expire` deletes each object that many whole days after it was written, objects that exist already included. Adding or shortening it therefore deletes older objects after the `apply`, although the plan calls the data retained. Uploads in parts that stay unfinished for seven days go as well.

`lock` keeps an app from replacing or deleting an object. Each object is held for `expire` from the time it was written, or for 36,500 days without `expire`. State `expire` beside `lock` if you ever want that disk space back.

- With both, an object leaves the listing at that age, and its key is free again. Its content leaves the disk after the same time again
- Locking a bucket with objects gives them the same hold. Replacements are refused from the start of that change
- Uploads in parts that began before the lock would escape it. `apply` then fails and names the key of one
- Finish or abort that upload with the app's key, then apply again
- Raising `expire` extends present holds, and lowering it leaves them as they are
- Unlocking lets the app replace and delete again. Holds stay until their end, and replaced content leaves the disk a day later

Locks protect against the app and not against an operator. Whoever has the administrator key of the server or root on its machine can delete the data, and so can `destroy --delete`.

## [03]-[REMOVAL]

Buckets outlast their declaration. The next `apply` stops a server that no declaration uses and keeps its volume. On an `instance` that other apps still use, it deletes the access key, ends public reads and removes the `expire` rule. Objects and holds stay. Once you declare the bucket again, the app finds its objects under the same key.

`zirbana destroy production --apply --delete app:shop/bucket:documents` deletes the data:
- When nothing else is on the server, the whole volume goes, locked objects included
- When the server holds other data, SeaweedFS refuses a bucket with objects in it. Empty it before you take it out of the definition
- Locked buckets on such a server cannot be deleted before their last hold ends

No option limits the size of a bucket. It shares the disk of its machine with every other service there. Its server cannot [move](backup-and-movement.md#06-moves) to another machine.

## [04]-[NOT_BUILT]

- `lock` means at every supplier that nobody replaces or deletes the visible object
- Object Lock of S3 protects a version alone, as a newer version or delete marker can hide it. The app's policy also has to demand conditional writes
- Backblaze B2 judges no conditional write, so it cannot serve a locked bucket. Bucket locks of Cloudflare R2 prevent both changes
- `cors` is an option of its own. Who may read an object and which website may ask for it are separate decisions
- Public objects are served through a route, and the proxy reads them with a key of its own. Their address then survives a change of supplier
- Moves copy versions, delete markers, metadata and holds, and are refused where the target cannot represent one of them
- Moves compare checksums. Equal ETags or sizes do not prove equal content
- Before the switch, a move also ends open uploads and presigned URLs, which would still write to the old bucket
