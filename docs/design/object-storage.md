# [OBJECT_STORAGE]

Buckets read and written through the S3 API on every supplier.

## [01]-[REQUEST]

```ts
const uploads = bucket({ public: true, expires: '30d' });
const invoices = bucket('invoices', { lock: '2555d' });

environment('production', {
    services: {
        bucket: [
            cloudflare.r2({ serves: [uploads] }),
            selfHosted.seaweedfs({ on: [box1, box2, box3], serves: [invoices] }),
        ],
    },
});
```

| [INDEX] | [OPTION]  | [DEFAULT]  | [EFFECT]                                                                          |
| :-----: | :-------- | :--------- | :-------------------------------------------------------------------------------- |
|  [01]   | `public`  | `false`    | Anyone can `GET` and `HEAD` an object. Listings and writes stay signed            |
|  [02]   | `expires` | Never      | Objects are deleted that many whole days after their write                        |
|  [03]   | `lock`    | None       | No app key replaces or deletes an object for that time, `true` for no end         |
|  [04]   | `cors`    | Any origin | `GET`, `HEAD`, `PUT`, `DELETE`, every header, `ETag` exposed, cached for one hour |

Apps read `UPLOADS_ENDPOINT`, `UPLOADS_BUCKET`, `UPLOADS_REGION`, `UPLOADS_ACCESS_KEY_ID`, `UPLOADS_SECRET_ACCESS_KEY`, `UPLOADS_FORCE_PATH_STYLE` and `UPLOADS_PUBLIC_URL`.

## [02]-[CONTRACT]

- Objects take `PutObject`, `GetObject`, `HeadObject`, `DeleteObject`, `ListObjectsV2` and multipart uploads
- `PutObject` and `CompleteMultipartUpload` take `If-None-Match` and `If-Match`
- Browsers upload by a presigned `PUT`, or a presigned `UploadPart` for each part of a large file
- Tags, version IDs and `POST` forms sit outside the contract, since R2 implements none and no copy keeps a version ID
- Generated client settings use `WHEN_REQUIRED` checksums, since a presigned upload otherwise signs a checksum of an empty body
- Unfinished multipart uploads are aborted after 7 days, R2's own default
- Conditional creates run without SDK retries, since a retry after a lost reply is refused by its own write

## [03]-[SUPPLIERS]

| [INDEX] | [VALUE]                  | [ENDPOINT]  | [CONDITIONAL_WRITES]             | [LOCK]                                    |
| :-----: | :----------------------- | :---------- | :------------------------------- | :---------------------------------------- |
|  [01]   | `selfHosted.seaweedfs()` | Own         | Native                           | Object Lock, conditional writes at proxy  |
|  [02]   | `selfHosted.rustfs()`    | Own         | Native                           | Object Lock, conditional writes at proxy  |
|  [03]   | `selfHosted.garage()`    | Own         | Refused                          | Refused, no versioning                    |
|  [04]   | `aws.s3()`               | Regional    | Native                           | Object Lock and a bucket policy           |
|  [05]   | `cloudflare.r2()`        | Per account | Native                           | Bucket lock rule                          |
|  [06]   | `google.cloudStorage()`  | S3 gateway  | `x-goog-if-generation-match`     | Bucket retention policy                   |
|  [07]   | `azure.blobStorage()`    | S3 gateway  | Blob `If-Match`, `If-None-Match` | Container immutability policy, legal hold |
|  [08]   | `digitalocean.spaces()`  | Regional    | Tested by the first apply        | Refused, no Object Lock                   |
|  [09]   | `backblaze.b2()`         | Regional    | Refused, answers 501             | Refused, any write replaces what is shown |
|  [10]   | `s3Compatible()`         | Stated      | Tested by the first apply        | Stated                                    |

- Object Lock retains every version and accepts a new one above it. S3 adds a policy denying deletes and any write without `If-None-Match`
- Default retention is `GOVERNANCE` for as long as an object lives, 36,500 days for `lock: true`, the longest period S3 takes
- Administrator keys alone bypass it
- Versions left behind by an expired object, or by a removed `lock`, are deleted a day after their retention ends
- Self-hosted stores refuse replacements at their proxy, which adds `If-None-Match: *`. SigV4 checks listed headers alone, and signatures stay valid
- `expires` shorter than `lock` is refused
- Bucket lock rules, retention policies and immutability policies refuse a replacement themselves
- R2 accepts one write each second to one object key, which plans state

S3 gateways are a role of the engine binary beside the environment's proxies. They verify each app's signature, map conditions to the store's own and keep every object's S3 `ETag` and part sizes in metadata. Parts of an upload go to a staging object that is copied to its key under the write's condition.

## [04]-[ACCESS]

- Each app holds its own key, limited to one bucket: read, write, delete and list, without delete under `lock`
- Keys come from IAM users on S3, SeaweedFS and RustFS, scoped API tokens on R2, HMAC keys on Cloud Storage and application keys on B2
- Bucket options change with the engine's administrator key alone
- Retiring a key on SeaweedFS uses `UpdateAccessKey` with `Inactive`, since `SetUserStatus` is missing from later listings
- Bucket names join project, environment and request with a hash of the account, cut to 63 characters
- Names in Cloud Storage, B2 and S3's global namespace are unique across every customer
- Lost replies to key creation leave an unrecorded key, which the next run deletes before creating another

## [05]-[PUBLIC_ADDRESSES]

Public buckets answer at `<request>.<domain>` through the environment's `edge`, else through its `ingress`:
- `UPLOADS_PUBLIC_URL` stays the same through a move, and locally it is `<endpoint>/<bucket>`
- Edges read a private S3 or Spaces bucket with a signed origin request, and the bucket itself stays closed to the public
- R2 behind Cloudflare attaches its custom domain. `r2.dev` is rate limited and unused
- `route(uploads, { host })` gives another name, and `route` limits and access rules apply to buckets

## [06]-[SELF_HOSTED]

- SeaweedFS runs `weed server -s3` with `-s3.autoCreateBucket=false`, and the proxy is the one path to port 8333
- Administrator and encryption keys are generated before first start, since a store without an identity accepts every request
- Volume growth is one volume per new collection, since the default of 7 exhausts a small disk at the third bucket
- Expiry needs `s3.lifecycle.run-shard` in `weed shell`, which the machine agent runs daily and reads line by line, since a halted pass exits 0
- Stores on 3 machines keep 2 copies on separate racks (`-master.defaultReplication=010`) and accept writes through one loss. Pairs stop writes
- RustFS spreads erasure-coded parts over drives fixed at creation, and another machine count is a move

## [07]-[OPERATIONS]

| [INDEX] | [EVENT]                   | [ENGINE]                                                                                    |
| :-----: | :------------------------ | :------------------------------------------------------------------------------------------ |
|  [01]   | Create                    | Bucket with owner tag or label, options, then key. R2 holds no tag and is owned by its name |
|  [02]   | Shorter `expires`         | Plan counts the objects that expire at once                                                 |
|  [03]   | Added `lock`              | Applies to later writes. Object Lock on an existing bucket turns versioning on              |
|  [04]   | Shorter or removed `lock` | Refused where the supplier's retention is locked, else an approved change                   |
|  [05]   | New region or supplier    | Move                                                                                        |
|  [06]   | Failed store              | Self-hosted copies serve on. Hosted failures surface as the provider's code and request ID  |
|  [07]   | Removed request           | Key is revoked, bucket and objects stay until an operator deletes them                      |

Moves copy object by object, and the target's listing is the only record of progress:
1. List both sides in key order and copy each key with a different size or `ETag`
2. Read with `If-Match` of the listed `ETag`. Keys that answer 412 wait for the next pass
3. Copy part for part, which reproduces a multipart `ETag`, and check each part's MD5
4. Keep `Content-Type`, `Cache-Control`, `Content-Disposition`, `Content-Encoding`, `Content-Language`, `Expires` and `x-amz-meta-*`
5. Repeat until passes stop shrinking, revoke the source's writes, and run one last pass
6. Switch variables once a pass finds nothing to copy or delete

R2 requires equal part sizes before the last part, and moves into it name each object that differs before the write fence.
