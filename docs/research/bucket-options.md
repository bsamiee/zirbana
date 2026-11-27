# [BUCKET_OPTIONS]

Design of a bucket's options and addresses as one form across every form of object storage: what `public`, `expire`, and `lock` of a `bucket` request give a consumer under SeaweedFS on one machine, on several, in a cluster, under Cloudflare R2, and under Backblaze B2, the address a browser reads a public object at and sends a presigned request to, and how a bucket moves between forms. This is the file's second design round, written on 2026-11-25 at `BASE` `75f9e38` against `research/behind/second-round-bucket-options.md` (another runner's `overturn` of the first round on migration, retention, and browser access) and trial [04] of that day, which found R2 refusing presigned bucket-level calls and B2 answering 501 to conditional writes. The first round read specs at `6b4f043`, SeaweedFS at tag `4.55`, the Cloudflare and Backblaze Terraform providers at `v5.29.0` and `v0.14.1`, and vendor pages on 2026-11-25, with notes at `<scratchpad>/agents/design-bucket-address/`; this round read SeaweedFS's object lock and lifecycle source and both providers' lock, token, and key schemas at the same tags through the GitHub API, and Cloudflare's and Backblaze's pages on lock, data location, tokens, custom domains, cache rules, and CORS that day. No file `READS` names was being written at the start or before the second round; `research/delivery.md` holds uncommitted lines of another agent, read as context alone. Two trials ran on this Mac's Colima guest (Docker 29.5.2, 4 CPUs, 6 GiB): the first round's, SeaweedFS 4.55 behind Traefik v3.8.0 under `<scratchpad>/agents/design-bucket-address/trial/`, and this round's, SeaweedFS 4.55 under decisions [265] and [266] probed by boto3 (`<scratchpad>/agents/design-bucket-options-2/trial/trial.py`, output beside it), in a container named `zirbana-trial-design-bucket-options-2-sw` removed with its volume, from the image already held, with no pull. Rows of section 06 use `[new-N]`, and this file decides nothing.

## [01]-[TOPIC]

Every company of `research/coverage.md` holds object storage in its first year: receipts and statements a server writes, uploads a browser or a phone sends straight to the store, and images, renditions, or firmware anyone reads by address. Five facts decide the form. A presigned request is signed for one host, so the address app code signs against must be the address the browser reaches, which no self-hosted form gives today (decision [334] hands a private `http://<host>:<port>`). A public object is read at an address users see and other rows store, so that address must survive a move from SeaweedFS to a vendor. A presigned URL holds its own authority and a browser sends no credential with `Access-Control-Allow-Origin: *`, so an origin list restricts nothing, and origins a customer adds at run time are in no definition. A version id is assigned by the store that receives a write and no copy can set it, so an app that stores one breaks on the first move, while an app that writes each key once keeps every reference across any move; the need behind "keep each version" in the ten companies is a record no one alters (the ledger's statements, the shop's invoices), which a lock states and every form holds. A bucket that apps write while it copies loses writes unless one store at a time accepts them. The form below gives every bucket one `ENDPOINT` that app code and browsers both reach, gives a public bucket one `PUBLIC_URL` on the backend's own zone under every form, gives every bucket one CORS rule of `*`, replaces `versions` with `lock`, and moves a bucket under a write fence with the engine as the record of what was copied.

## [02]-[WHAT_A_CONSUMER_WRITES]

A shop with three people and no money: `api` in Node takes orders and signs uploads, `render` in Python makes thumbnails, product images are public, invoices stay unaltered for seven years, and a browser's raw uploads expire after a day. App files, identical at every size:

```typescript
// apps/api/app.ts
import { app, bucket, node, postgres, queue } from 'zirbana';

export const images = bucket('images', { public: true });
export const thumbs = queue('thumbs');

export const api = app('api', node('./apps/api'), {
    needs: { db: postgres({ structure: './sql' }), images, thumbs, invoices: bucket({ lock: '2557d' }), uploads: bucket({ expire: '1d' }) },
    processes: { web: { entry: 'dist/server.js', port: 3000 } },
});

// apps/render/app.ts
import { app, python } from 'zirbana';
import { images, thumbs } from '../api/app.ts';

export const render = app('render', python('./apps/render'), { needs: { images, thumbs } });
```

No money, the one machine the shop already rents, reached by SSH, and buckets at R2, which already holds the backend's state as its one object vendor (`research/shape-whole.md` [new-1]):

```typescript
// backend.ts, in the form of `research/shape-whole.md` section 02.1
export default backend('shop', {
    network: tailscale.tailnet(),
    forms: [cloudflare.r2()],
    backup: backblaze.b2(),
    apps: [api, render],
    environments: [environment('production', {
        zone: cloudflare.zone('shop.example'),
        machines: [machine('one', ssh({ host: '203.0.113.10', user: 'root' }))],
        routes: [route(api.processes.web)],
    })],
});
```

Fifty people, three machines in a cluster, buckets where they were. Lines marked `+` are added and `~` changed:

```typescript
    environments: [environment('production', {
        zone: cloudflare.zone('shop.example'),
        machines: ['one', 'two', 'three'].map(box),                        // ~
        scheduling: 'cluster',                                             // +
        routes: [route(api.processes.web)],
    })],
```

What the difference holds:
- No app row changes: `api` and `render` read `ENDPOINT`, `REGION`, `BUCKET`, the key pair, and `images`'s `PUBLIC_URL` from their record
- `backup: backblaze.b2()` names the backup target, which `research/delivery.md` (uncommitted) asks of a backend whose state vendor holds no versioned bucket under a default lock, and `forms` names R2 so two object vendors are no refusal of `research/shape-whole.md` [new-1]
- A later change of the buckets' form, to SeaweedFS on the cluster to cut storage cost or back, is a `forms` row the plan shows as a move of section 03.6, and `PUBLIC_URL` keeps its value through it
- B2 serves `backup` and no request bucket: it answered 501 to conditional writes that SeaweedFS and R2 serve (trial [04]), so an app using one would break on a move to B2, against `BRIEF.md` decision [70]; the owner's choice of section 05 keeps that open at its cost
- `cors` appears nowhere: every bucket takes one rule of `*`
- A name users see other than `images.shop.example` is `route(images, { subdomain: 'cdn' })`, written on the day the shop chooses it; a later change keeps the old host serving as an alias (section 03.2)

Words the request holds after this design, and each fact it carries:

| [INDEX] | [WORD]   | [FACT]                                                                 | [DEFAULT] |
| :-----: | :------- | :--------------------------------------------------------------------- | :-------- |
|  [01]   | Name     | A bucket the backend owns, which every app passing it reads and writes | Private   |
|  [02]   | `public` | Anyone reads each object by its address with no key                    | `false`   |
|  [03]   | `expire` | Whole days after which each object is deleted                          | Never     |
|  [04]   | `lock`   | Whole days during which no app key deletes what each write stored      | None      |

`lock` takes a time of decision [102], which holds no year, so seven years is `'2557d'`. Each need's key of a locked bucket holds no delete on any form, so an object leaves only by `expire`: under R2 a delete of a locked key answers 409 `ObjectLockedByBucketPolicy` (`r2/buckets/bucket-locks/`, 2026-10-28), under SeaweedFS a key with no `s3:DeleteObject` answered 403 and the object stayed readable (third round's trial), and under B2 a delete by name needs `deleteFiles` (`docs/cloud-storage-s3-compatible-app-keys`, unrun). An overwrite stays split: R2 answers 409, while SeaweedFS answered 200 with a new current version and the locked one kept (trial rows [D5] to [D10] of section 03.1), and no SeaweedFS setting refuses it, since it holds no `s3:if-none-match` condition key (third round), so an app writes each key of a locked bucket once, the plan states that beside each `lock` bucket, and the engine's daily lifecycle pass reports a locked key holding a second version as an alert.

## [03]-[WHAT_THE_ENGINE_DOES]

### [03.1]-[FORMS]

Each option by form, as the engine sets it and as an app reads it, B2's column serving the owner's option (b) of section 05 alone:

| [INDEX] | [OPTION]          | [SEAWEEDFS]                                                                                                    | [R2]                                                                                       | [B2]                                                                                                       |
| :-----: | :---------------- | :------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------- |
|  [01]   | `ENDPOINT`        | `https://s3.<zone>` through the proxy, `http://127.0.0.1:<port>` under `local`                                 | `https://<account>.r2.cloudflarestorage.com`, `<account>.<jurisdiction>.` where one is set | `https://s3.<region>.backblazeb2.com`                                                                      |
|  [02]   | `public`          | Policy `Principal: *`, `s3:GetObject` on `<bucket>/*`; a host the proxy prefixes with `/<bucket>`              | `cloudflare_r2_custom_domain` on the zone                                                  | `bucket_type = "allPublic"`; a proxied CNAME to `f00N.backblazeb2.com`, a rewrite rule to `/file/<bucket>` |
|  [03]   | `PUBLIC_URL`      | `https://<host>.<zone>`                                                                                        | Same                                                                                       | Same                                                                                                       |
|  [04]   | CORS              | `PutBucketCors` of the one rule                                                                                | `cloudflare_r2_bucket_cors` of the one rule                                                | Native `cors_rules`: `s3_get`, `s3_head`, `s3_put`, `b2_download_file_by_name` from `*`                    |
|  [05]   | `expire`          | Lifecycle `Expiration`, applied by the engine's `s3.lifecycle.run-shard` pass                                  | `cloudflare_r2_bucket_lifecycle` `deleteObjectsTransition`                                 | `days_from_uploading_to_hiding = N`                                                                        |
|  [06]   | Unfinished upload | `AbortIncompleteMultipartUpload` after 7 days                                                                  | `abort_multipart_uploads_transition` of 7 days, in every rule list                         | `days_from_starting_to_canceling_unfinished_large_files = 7`                                               |
|  [07]   | Replaced contents | Gone at once, versioning off                                                                                   | Gone at once, no versioning                                                                | `days_from_hiding_to_deleting = 1` on every name                                                           |
|  [08]   | `lock`            | Bucket made with object lock, a default `GOVERNANCE` retention of N days, noncurrent versions expiring after 1 | `cloudflare_r2_bucket_lock` rule `Age` of N days, prefix `""`                              | Every bucket made with file lock, `lock` its default `governance` retention of N days                      |
|  [09]   | Key               | IAM user per need, policy on its bucket, no tagging, no delete under `lock` (decision [281])                   | `cloudflare_account_token` scoped to its bucket                                            | `b2_application_key` with `bucket_ids`, no `deleteFiles` under `lock`                                      |
|  [10]   | Write fence       | `PutUserPolicy` of read and list alone                                                                         | Token `policies` of Object Read alone, changed in place                                    | Key deleted, so reads stop too                                                                             |

- Self-hosted members take S3 calls signed by the admin key, read back by each `Get` and set again where they differ (decision [464]); hosted forms take the vendor's Terraform resources, read back by `tofu plan`, since `BRIEF.md` decision [18] runs every vendor resource through OpenTofu and both providers type every option as a resource attribute (`cloudflare_r2_bucket_cors`, `_lifecycle`, `_lock`, `cloudflare_r2_custom_domain`, and `cloudflare_account_token` at `v5.29.0`; `bucket_type`, `cors_rules`, `lifecycle_rules`, `file_lock_configuration` of `b2_bucket` and `bucket_ids` of `b2_application_key` at `v0.14.1`)
- Trial [04] of 2026-11-25 settles that split: R2 answered 400 to a presigned `CreateBucket` and to presigned reads of versioning, CORS, and lifecycle, and B2 501 to a presigned `CreateBucket`, while object calls and listings passed presigned on both, so bucket calls reach a vendor through its provider alone and `rusty-s3`'s presigned calls of decision [544] serve SeaweedFS and every form's object calls
- Open-rows-8 [new-4] sets B2's options by S3 calls; the B2 resource holds each of them, so its `PutBucketAcl` and lifecycle documents leave for one mechanism per form
- B2's native operations are `b2_download_file_by_name`, `b2_download_file_by_id`, `b2_upload_file`, `b2_upload_part`, and the S3 `Delete`, `Get`, `Head`, and `Put`, rules set through `PutBucketCors` cover S3 operations alone, and the public host through Cloudflare reads by `b2_download_file_by_name`, so only a native rule naming both serves one bucket; `*` must be the rule's only origin (`docs/cloud-storage-cross-origin-resource-sharing-rules`, 2025-07-17)
- B2 serves no custom domain itself, and Backblaze's own guide fronts a public bucket with a proxied CNAME and a URL Rewrite Rule of `concat("/file/<bucket>", http.request.uri.path)` on Cloudflare's free plan, the rule keeping the host from reading another customer's public bucket (`docs/cloud-storage-deliver-public-backblaze-b2-content-through-cloudflare-cdn`, 2026-06-26), which the engine writes as a `cloudflare_ruleset` of phase `http_request_transform`
- B2 keeps every version (`docs/cloud-storage-s3-compatible-api-bucket-versions`), its lifecycle values are positive days, so `days_from_hiding_to_deleting = 1` is the shortest it holds (`docs/cloud-storage-lifecycle-rules`, 2026-02-05), and that value governs every version that is not current (`b2/templates.go:342-346` at `v0.14.1`)
- `expire: N` therefore means one thing on every form, the key unreadable after N days, and B2 alone holds the bytes hidden and billed a day longer, as it holds an overwritten object's old contents for a day
- Under `lock` the noncurrent and hidden days stay 1 on SeaweedFS and B2, and each version's own retention holds it to its end, so no form keeps bytes `lock` days past `expire` where R2 deletes at `expire`; whether each lifecycle pass returns to a version its retention refused is the run of section 05, and failing it, those days take N and the plan states the tail
- `is_file_lock_enabled` of `b2_bucket` is `ForceNew` (`b2/templates.go:266-275`) while B2 itself turns file lock on for an existing bucket and never off (`apidocs/b2-update-bucket`), so every B2 bucket is made with it on and `default_retention` mode `none`, and `lock` changes that retention in place, at the cost that no B2 bucket holds source replication; SeaweedFS and R2 add `lock` in place too (trial row [E3], `r2/buckets/bucket-locks/`)
- `jurisdiction` of `cloudflare_r2_bucket` requires a replace, and R2 states "Once an R2 bucket is created, the jurisdiction cannot be changed" (`r2/reference/data-location/`, 2026-08-19), so a jurisdiction is set at a bucket's first apply, and a change is a move
- `policies` of `cloudflare_account_token` carries no replace modifier (`internal/services/account_token/schema.go:70` at `v5.29.0`), so the fence changes a token's permission while its key pair stays; every attribute of `b2_application_key` is `ForceNew`, so B2 holds no fence but the key's removal
- `cloudflare_r2_bucket_lifecycle` holds the bucket's whole rule list (`internal/services/r2_bucket_lifecycle/schema.go:47` at `v5.29.0`), so an `expire` rule replaces R2's default abort rule of 7 days, and the engine writes that rule in every bucket's list
- R2's lock rules take precedence over lifecycle rules (`r2/buckets/bucket-locks/`), and SeaweedFS's governance retention refused a version's delete to the admin key until it sent the bypass header (trial rows [D9], [D10]), so `expire` shorter than `lock` is refused at check by name, since the two state contradicting days
- Under `'cluster'` SeaweedFS runs as a StatefulSet, each host is an `HTTPRoute` of the environment's Gateway, the public host's prefix a `URLRewrite` filter of `ReplacePrefixMatch`, and the lifecycle pass a `CronJob` running `weed shell` with `-master` at the master's Service and `-s3` at the S3 gRPC port of the same Service, which the command requires (`weed/shell/command_s3_lifecycle_run_shard.go:56-57` at `4.55`), its cursors kept under the filer's `/etc/s3/lifecycle/daily-cursors/`, so a pass a pod loses resumes
- A StatefulSet keeps a pod's name and volume and copies no data, so a bucket's recovery under a cluster is its backup alone (`research/delivery.md` section 05), as on one machine
- RustFS takes SeaweedFS's column with no pass of its own (`research/behind/stores.md` O3), its enforcement in one container unverified
- RustFS 1.0.6 gave SeaweedFS 4.55's answers on presign, policy, ACL, versioning, lifecycle storage, CORS, conditional writes, tagging, and lock
- RustFS 1.0.6 also answers `PutBucketWebsite` and sends S3 notifications, where SeaweedFS answers `NotImplemented` and holds filer webhooks
- RustFS 1.0.6 refuses ACL authorization by design and fetches `version.rustfs.com/latest.json` unless `RUSTFS_CHECK_UPDATE=false`
- RustFS 1.0.6 serves SSE-S3 only with `RUSTFS_SSE_S3_MASTER_KEY` set, and refuses it as `InvalidRequest` before

Trial on SeaweedFS 4.55 under decisions [265] and [266], an app key of decision [281] per bucket, boto3 signing:

| [INDEX] | [REQUEST]                                                               | [ANSWER]                                          |
| :-----: | :---------------------------------------------------------------------- | :------------------------------------------------ |
|  [01]   | Preflight of a presigned `PUT` from three origins, one rule of `*`      | 200, origin echoed, `GET, HEAD, PUT`              |
|  [02]   | Presigned `PUT` from an origin no route states                          | 200, `ETag` exposed                               |
|  [03]   | Preflight of `DELETE`, then `POST`                                      | 200 with no `Allow-Methods`, refused by a browser |
|  [04]   | `PutObject`, `DeleteObject` after the key's policy turned read and list | 403 `AccessDenied` each                           |
|  [05]   | `GetObject`, `ListObjectsV2` after the fence                            | 200 each                                          |
|  [06]   | `UploadPart` and `CompleteMultipartUpload` of an upload opened before   | 403 each, the upload listed to the admin          |
|  [07]   | Presigned `PUT` made before the fence                                   | 403                                               |
|  [08]   | Overwrite of a key by equal size inside one second, then a listing      | New `ETag`, same `LastModified`                   |
|  [09]   | `CreateBucket` with object lock, then its versioning                    | `Enabled`                                         |
|  [10]   | `PutObjectLockConfiguration`, `GOVERNANCE` of 1 day                     | 200                                               |
|  [11]   | Second write of a locked key by the app key                             | 200, a new current version                        |
|  [12]   | Plain delete by the app key                                             | 204, a delete marker, the key 404                 |
|  [13]   | Delete of the first version by the app key                              | 403                                               |
|  [14]   | Delete of the first version by the admin key                            | 403                                               |
|  [15]   | Same with `x-amz-bypass-governance-retention: true`                     | 204                                               |
|  [16]   | Lock configuration on an existing bucket with versioning off            | 409 `InvalidBucketState`                          |
|  [17]   | Same after `PutBucketVersioning`, then a write                          | 200, the write retained to a day later            |

- Row [C1] is why a move compares a listing's `ETag` and never `LastModified` alone: an overwrite inside one second kept its time and size
- SeaweedFS echoed each origin with `Access-Control-Allow-Credentials: true` (row [A1]), which grants nothing, since S3 reads no cookie and each request's authority is its signature
- SeaweedFS holds object lock at `4.55` in `weed/s3api/s3api_object_retention.go` and `s3api_bucket_handlers_object_lock_config.go`, needing versioning on (`isObjectLockAvailable`, `s3api_object_retention.go:666-680`), and its lifecycle evaluates `NoncurrentVersionExpiration` (`weed/s3api/s3lifecycle/action_kind.go`), which no run here applied

### [03.2]-[ADDRESSES]

One address for every caller of a bucket's API:
- With a zone, the proxy instance of each machine with a public address routes `s3.<zone>` to the instance's S3 port over the private network, matching each bucket share's path prefix and no other path, so `ListBuckets` and the IAM API at `/` answer 404 from the proxy
- Its DNS record stays DNS-only under every route form, since a proxied record would send each server's upload through the zone vendor's edge and its body limit
- Each machine's CoreDNS (`research/growth.md` [new-5]) answers that name with a proxy's private address, so a server's own calls stay on the private network under the same name and certificate
- Its certificate is publicly trusted and ordered by DNS-01 under every route form, since a browser reaches it with no edge in front, where routes under `cloudflare.proxy()` hold Origin CA certificates (`research/growth.md` [new-7])
- Under `'cluster'` pods resolve through K3s's CoreDNS (`research/growth.md` section 03.3 row [02]), which takes the same line through its `coredns-custom` ConfigMap
- The S3 host's record lists each proxy with a public address, and a machine reached through a Cloudflare Tunnel (`research/shape-whole.md` section 02.4 row [05]) adds none, since its uploads reach the instance from a listed proxy over the private network; growth adds machines to an environment that already holds a public address, so the host never moves behind a Tunnel
- Only an environment with no public address from its first apply makes the S3 host a Tunnel route, under the 100 MB body a proxied request holds on Cloudflare's Free and Pro plans (`cache/concepts/default-cache-behavior/`), and its plan states that bound from that first apply, so no app meets it later
- Every form holds one upload contract, which `docs/SHAPE.md` section 05.1 states: a presigned `PUT` of one object, or for a larger file the server's `CreateMultipartUpload`, presigned `UploadPart` `PUT`s from the browser, and the server's `CompleteMultipartUpload`, since R2 presigns no `POST` (`r2/api/s3/presigned-urls/`) and B2's native CORS names no S3 `POST`
- That contract's object calls are `PUT`, `GET`, `HEAD`, plain `DELETE`, and a listing, with no tagging and no version id: R2 implements no `PutObjectTagging`, `GetObjectTagging`, or `x-amz-tagging` (`r2/api/s3/api/`) and answers 501 to `DELETE ?versionId` (trial [04] F3), so decision [281]'s policy drops tagging and SeaweedFS under `local` refuses what R2 refuses
- R2 holds one write per second to one key and answers 429 past it (`r2/platform/limits/`), which the plan states beside each R2 bucket
- Conditional writes (`If-None-Match`, `If-Match`) pass on SeaweedFS and R2 and answered 501 on B2 (trial [04]), so B2 serves `backup` alone and no request bucket, and `local`'s contract holds no call a later form refuses
- An R2 bucket with a jurisdiction answers at `https://<account>.<jurisdiction>.r2.cloudflarestorage.com` alone (`r2/reference/data-location/`), so `ENDPOINT` names it, and a location hint, a best effort and no guarantee there, never stands for residency; which environments take a jurisdiction is `research/shape-whole.md` section 05.3 row [05], open
- Without a zone, `ENDPOINT` stays the private `http://<host>:<port>` of decision [334], and `public` is refused by name, since no browser has a route there either
- Under `local`, `ENDPOINT` is the instance's loopback port and `PUBLIC_URL` `http://127.0.0.1:<port>/<bucket>`, which a browser on this computer reaches

Trial on SeaweedFS 4.55 behind Traefik v3.8.0, `curl` resolving each name to the proxy on port 443, a share key of decision [281] over two buckets:

| [INDEX] | [REQUEST]                                                           | [ANSWER]                      |
| :-----: | :------------------------------------------------------------------ | :---------------------------- |
|  [01]   | Signed `PutObject`, `GetObject`, `ListObjectsV2` through the proxy  | 200 each                      |
|  [02]   | Signed `ListBuckets` and IAM `ListUsers` at `/`                     | 404 from the proxy            |
|  [03]   | Presigned `PUT` and `GET` made offline for the public host          | 200 each                      |
|  [04]   | Presign made for the private host, sent to the public host          | 403 `SignatureDoesNotMatch`   |
|  [05]   | Preflight `PUT` from a route origin, then from another origin       | 200 with the origin, then 403 |
|  [06]   | Presigned multipart upload of three parts from a route origin       | 200 each, `ETag` exposed      |
|  [07]   | Keys `a b`, `a+b`, `ü`, `dir%2Fx`, and a `Range` at the public host | 200 each, 206                 |
|  [08]   | Anonymous `GET` and `HEAD` at `<PUBLIC_URL>/<key>`                  | 200, any origin echoed        |
|  [09]   | Anonymous listing at `<PUBLIC_URL>/`                                | 403                           |
|  [10]   | Anonymous `PUT` at the public host, then at the S3 host             | 404, then 403                 |
|  [11]   | Anonymous `GET` of the private bucket                               | 403                           |

- Row [04] is the fault a second endpoint invites: a presign over a client of the private address fails at the browser alone, and passes under `local`, where both addresses are one
- SeaweedFS 4.55 verifies a signature against each host the request's `X-Forwarded-Host`, `X-Forwarded-Port`, and `Host` allow, with `-s3.externalUrl` tried first where set (`weed/s3api/auth_signature_v4.go:1047-1130`), so no flag of decision [265] changes
- The public host's router matches `GET`, `HEAD`, and `OPTIONS` and adds the prefix `/<bucket>`, so `<PUBLIC_URL>/<key>` is one form on all three columns of section 03.1

Public host, one label under the zone as every host of `research/shape-whole.md` [new-6] at `HEAD`, since Universal SSL covers the root and first-level names alone (`ssl/edge-certificates/universal-ssl/limitations/`):
- A named bucket takes its name (`images.shop.example`), and an unnamed one `<app>-<key>` with the key in kebab case (`api-product-images`)
- An environment's `label` makes them `images-<label>` and `s3-<label>`, the form of every derived host, and a preview copy's `pr-<number>` the same way
- A host equal to a route's or a derived host's (`auth`, `hooks`, `mail`, `s3`) is refused by name
- `route(<bucket>, { subdomain })` replaces it, a public bucket joining a process and a container as a route's target, printed by the reference its builder attaches as a process reference is
- R2 issues each custom domain its own certificate through Cloudflare for SaaS, which Advanced Certificate Manager does not replace (`r2/reference/data-security/`, 2026-04-21), and the zone must sit in the R2 account (`r2/buckets/public-buckets/`, 2026-11-12)
- A route form of `cloudflare.proxy()` proxies the public host on SeaweedFS as R2's always is, and under B2 the record is proxied whatever the route form, since B2 serves no custom host and a Host override is Enterprise-only (`rules/origin-rules/`); a zone not at Cloudflare refuses `public` under R2 and B2 by name
- Each public host behind Cloudflare takes a Cache Rule of edge TTL `bypass_by_default`, "Use cache control-header if present, bypass cache if not" (`cache/how-to/cache-rules/settings/`, 2026-10-15)
- `PUBLIC_URL` therefore serves an object no staler than the `Cache-Control` its upload stated, on every form, the bound a browser's own cache already holds, and `ENDPOINT` reads the store itself; an app that overwrites a public key with a long `max-age` is served the old object until it ages out, which the plan states, and a key written once per revision meets no stale read
- A public bucket's host set is recorded: a `route(<bucket>, { subdomain })` added or changed later adds its host and keeps each earlier host serving the same bucket as an alias, so a URL a row stored stays valid, and an alias leaves only by `zirbana delete <host>`, as a retired source does
- R2 serves a bucket at more than one custom domain ("Access through other domains … are unaffected", `r2/buckets/public-buckets/`, 2026-11-12), the SeaweedFS proxy router and B2's rewrite rule each match a list of hosts, so every form holds aliases
- Cloudflare's CDN terms (updated 2026-09-28) let it limit a non-Enterprise zone that serves "video or a disproportionate percentage of pictures, audio files, or other large files" through its CDN without a paid service, R2 among the Developer Platform's, so the plan states that term beside each public bucket a proxied record serves from SeaweedFS or B2, and R2 alone serves video through that CDN within it

### [03.3]-[CORS]

Every bucket on every form, `local` included, takes one rule written at its creation and read back by each plan: `GET`, `HEAD`, and `PUT` from `*`, every request header, `ETag` exposed, a max age of 3600 seconds. Why no origin list:
- A browser reaches a private bucket by a presigned URL alone, whose signature is its whole authority, and with `Access-Control-Allow-Origin: *` a browser sends no cookie and reads no credentialed response (WHATWG Fetch, CORS check), so an origin list refuses only a page that already holds the URL, which any program outside a browser uses anyway
- Origins a customer adds at run time, the developer platform's customers' sites and a white-label tenant's own domain (`coverage.md` 01.10, 01.2), sit in no definition, so a list derived from routes refuses them, and this rule serves them with no word
- One constant rule fits B2's 100 rules of under 1,000 bytes each, needs no rewrite when a route changes, and no purge of R2's cache, where a cached object keeps old CORS headers until its hostname is purged (`r2/buckets/cors/`, 2026-09-23)
- `POST` and `DELETE` leave the rule, since the upload contract of section 03.2 sends neither from a browser, and a preflight of either answered 200 with no `Allow-Methods`, which a browser refuses (trial row [A3])
- An app that needs an origin restriction for a reason of its own enforces it where its server presigns, since the signature is issued there; no company of section 03.8 has one, and a word for it waits for one that does
- SeaweedFS uses a bucket's own rule and falls back to the server-wide list only where the bucket holds none (`weed/s3api/cors/middleware.go:42-67`), so decision [265]'s empty `-s3.allowedOrigins=` stays and `local` writes the same rule as a machine
- Each copy of an `each` environment takes buckets of its own, `<backend>-<environment>-pr-<number>-<key>`, removed with it (`research/delivery.md` [new-11]), and B2 holds 100 buckets per account (`docs/cloud-storage-buckets`), so `plan` refuses a bucket past it, printing how many fit, as `research/shape-whole.md` [new-16] refuses a copy past memory

### [03.4]-[JOINS]

| [INDEX] | [JOIN]                                                                                        | [STATED_BY]                   |
| :-----: | :-------------------------------------------------------------------------------------------- | :---------------------------- |
|  [01]   | `ENDPOINT` with the proxy's S3 host, its path prefixes, record, certificate, and CoreDNS line | The zone and the bucket share |
|  [02]   | Public host and its aliases with the proxy's router, R2's custom domains, or B2's records     | `public`, the zone, `routes`  |
|  [03]   | Bucket policy, public access type, or custom domain with `PUBLIC_URL` in each record          | `public`                      |
|  [04]   | Lifecycle rules with `expire`, `lock`, and the unfinished-upload rule                         | `expire`, `lock`              |
|  [05]   | Lock rule or default retention with the lifecycle's noncurrent and hidden days                | `lock`                        |
|  [06]   | One key per need with its bucket, a named bucket's key in every app that passes it            | `needs`                       |
|  [07]   | Each form's buckets, keys, and records with a move's fence, manifest, and the apps' release   | `forms`, the diff             |
|  [08]   | `ENDPOINT` with an R2 bucket's jurisdiction                                                   | The environment's residency   |

### [03.5]-[DERIVED_FACTS]

| [INDEX] | [FACT]                                             | [OWNER]                    | [WRITTEN]                | [CHANGED_BY]                               |
| :-----: | :------------------------------------------------- | :------------------------- | :----------------------- | :----------------------------------------- |
|  [01]   | Bucket's name at its form                          | Store's record             | First apply of the share | A move, which names the target anew        |
|  [02]   | Key pair per need                                  | Secret store               | First apply of the need  | Rotation, the need's removal, a move       |
|  [03]   | Public host set: the current host and its aliases  | Store's record             | Apply that adds a host   | A route of the bucket; `zirbana delete`    |
|  [04]   | Proxy routers for `s3.<zone>` and each public host | Each proxy's file provider | Each apply               | A share added or removed, `public` changed |
|  [05]   | Move: source, target, phase, and manifest          | Store's record             | Apply after the merge    | Each pass, until the source retires        |

- B2 names are global with 6 to 63 characters and R2's per account with 3 to 63 (`docs/cloud-storage-buckets`, `r2/buckets/create-buckets/`), so the engine names a vendor bucket `<backend>-<environment>-<key>` cut to 56 characters, lowercase letters, digits, and hyphens, then `-` and 6 random hexadecimal digits, and records it, so a long name or a name another account holds never fails an apply
- B2 refuses a bucket name that starts with `b2-`, a prefix it reserves, so a backend named `b2` or `b2-<word>` names no B2 bucket
- The CORS rule is a constant of section 03.3 and no derived fact

### [03.6]-[MOVES]

A change of a bucket's form, instance, or jurisdiction is a move the plan derives and shows, under `research/shape-whole.md` [new-5]: one store accepts writes at a time, the engine's own record says what was copied, and `rclone` v1.76.0 (MIT) only transfers, in a one-off container whose remotes the engine states as `RCLONE_CONFIG_*` variables. Over the applies after the merge, each resuming from its recorded phase:
1. Record source and target names, keys, and the phase in the store's record, before any byte moves
2. Create the target with its options, lock, CORS rule, and a key per need, then list the source, record each key's `ETag` and size as the manifest, and copy those keys with `rclone copy --files-from` while apps write to the source
3. Fence the source by the form's row [10] of section 03.1: writes, deletes, and open multipart uploads answer 403 while reads go on (trial rows [B1] to [B4])
4. List the fenced source and diff it against the manifest: copy each key that is new or whose `ETag` or size changed, delete at the target each key the source no longer holds, and update the manifest
5. Verify: the target's listing holds the source's keys and sizes, and each copied object's MD5 matched where `rclone` read one on both sides; a difference returns to step 4, which ends since the source is fenced
6. Release every app holding the bucket with the target's `ENDPOINT`, `REGION`, `BUCKET`, and key pair, as one release under `research/delivery.md`
7. Serve the public host set from the target once a request for a manifest key through a probe host on the target answers 200, then move each host
8. Retire the source with its data, read-only, until `zirbana delete` names it; a diff reverting the move while it is unfinished is refused by name, and a move back after the target took writes is a move of its own

What a move keeps and loses:

| [INDEX] | [THING]                              | [AFTER_A_MOVE]                                                                     |
| :-----: | :----------------------------------- | :--------------------------------------------------------------------------------- |
|  [01]   | App rows, app code, record names     | Unchanged                                                                          |
|  [02]   | `PUBLIC_URL` and its aliases         | Unchanged, so URLs stored in rows stay valid                                       |
|  [03]   | `ENDPOINT`, `REGION`, `BUCKET`, keys | New values at the release of step 6                                                |
|  [04]   | Current objects and deletes          | Equal to the source at the fence, deletes included                                 |
|  [05]   | Writes between steps 3 and 6         | Refused with 403, the window bounded by step 4's diff and the release              |
|  [06]   | Uploads open at the fence            | Refused; each client uploads again, and the source's aborts at retirement          |
|  [07]   | Expiry and lock clocks               | Restart at the copy, so `expire` deletes later and `lock` holds longer, never less |
|  [08]   | Locked versions behind a current one | Stay in the retired source, whose `zirbana delete` is refused until the last ends  |
|  [09]   | Presigned URLs made before step 3    | Refused, as each was signed by a key the fence narrowed                            |
|  [10]   | Public address during step 7         | Served by the source until the target answers; R2's gap is open in section 05      |

- `rclone copy` deletes nothing at its target, and `--update` and `sync` compare size and time, which passed an equal-size change inside the time tolerance (`fs/operations/operations.go:1695-1762` at `v1.76.0`, second round F1), so no `rclone` pass decides what changed; the manifest's `ETag` does, which changed where time and size did not (trial row [C1])
- Under B2 the fence removes the app's key, every attribute of `b2_application_key` being `ForceNew`, so reads fail as well from step 3 to step 6, which the plan states for a move out of B2
- A write fence costs a window of refused writes, as `research/shape-whole.md` [new-5] fences PostgreSQL; continuous replication would shrink it, and `weed filer.sync` serves SeaweedFS pairs alone, so one fenced method serves every pair, and a pair-specific replication is a later depth with its own trial
- With `versions` gone no app holds a version id, so a move loses no reference an app wrote (section 05 row [07])
- R2 adds and removes a custom domain's record itself (`r2/buckets/public-buckets/`) and takes "a few minutes to change from Initializing to Active", so step 7 attaches each host after the source stops serving it, and whether R2 attaches over a present record, which would close that gap, is a run of section 05

### [03.7]-[SHARING]

Against `research/queue-model.md` section 05:

| [INDEX] | [SHARING]                                         | [BOUND]                                                                                                                                                      | [HOLDS]  |
| :-----: | :------------------------------------------------ | :----------------------------------------------------------------------------------------------------------------------------------------------------------- | :------- |
|  [01]   | Every bucket of an environment on one SeaweedFS   | Disk: `s3.bucket.quota` needs a size no row states and holds only once `s3.bucket.quota.enforce -apply` runs                                                 | No       |
|  [02]   | SeaweedFS and PostgreSQL on one machine's disk    | `-volume.minFreeSpace` turns every volume read-only below its floor, 1% by default (`weed/command/server.go:73-74`, `:545`)                                  | Yes      |
|  [03]   | Every bucket's memory, volumes, and restore point | None per bucket: one process, one `filer.backup`                                                                                                             | No       |
|  [04]   | Every public host and the S3 host on a proxy      | One proxy per machine, as every route already shares                                                                                                         | Accepted |
|  [05]   | Buckets at one vendor account                     | A key per need bounds access alone; B2's caps and R2's API limits are per account (`cloud-storage-create-and-manage-caps-and-alerts`, `r2/platform/limits/`) | In part  |

- Rows [01] and [03] bite: one app's uploads can fill the disk every bucket writes to, which observation's disk alert reports, and `instance(bucket, '<name>', { serves })` splits an app's buckets onto a server of its own; SeaweedFS's `s3.bucket.quota` would bound it, and needs a size no row states
- SeaweedFS 4.55 enforces a quota only when `s3.bucket.quota.enforce -apply` runs, which its default `master.maintenance` scripts omit
- Those scripts run every `sleep_minutes = 17` and are skipped while an admin server is connected
- Enforce also turns a bucket under its quota back to writable
- A bucket can therefore run past its quota for up to one maintenance interval
- Row [02] bounds one direction alone: the engine raises `-volume.minFreeSpace` from 1% to the machine's reserve, so SeaweedFS turns read-only before PostgreSQL's WAL meets a full disk, while PostgreSQL can still fill the disk SeaweedFS needs, and the reserve allots no bucket a share
- Row [05] bites where an owner sets a B2 cap, which stops every bucket of the account at once; the engine sets none, and the plan names the account's buckets as one failure domain

### [03.8]-[COMPANIES]

| [INDEX] | [COMPANY]          | [NEEDS]                                                | [SERVED_BY]                                            | [NOT_SERVED]                                                                          |
| :-----: | :----------------- | :----------------------------------------------------- | :----------------------------------------------------- | :------------------------------------------------------------------------------------ |
|  [01]   | Marketplace        | Listing media, uploaded from the browser               | `public`, presigned `PUT` at `ENDPOINT`                | None                                                                                  |
|  [02]   | Tenant SaaS        | Private attachments, EU residency, tenants' domains    | Presigned `GET`; uploads from any tenant origin by `*` | Assets served at each tenant's own domain; R2 jurisdiction until residency is drafted |
|  [03]   | AI product         | Objects under a vector store                           | Bare `bucket()`, server calls; keys survive a move     | None                                                                                  |
|  [04]   | Ledger             | Statements and partner files kept unaltered            | `lock`, governance on every form                       | Compliance mode a regulator names                                                     |
|  [05]   | Device fleet       | Bulk sensor data, public firmware                      | `expire`, `public`                                     | None                                                                                  |
|  [06]   | Media pipeline     | Upload, transcode, thumbnail apps on one bucket, a CDN | Named bucket, `public` at R2 for video, by CDN terms   | Signed playback at a cached host                                                      |
|  [07]   | Analytics product  | Raw events and replays                                 | `expire`                                               | None                                                                                  |
|  [08]   | Mobile backend     | Uploads from phones, public media                      | Presigned `PUT`, `public`                              | None                                                                                  |
|  [09]   | Shop               | Product images at its own name, invoices kept          | `public`, a route of the bucket, `lock`                | None                                                                                  |
|  [10]   | Developer platform | Large payloads, uploads from customers' own sites      | Presigned `PUT` and multipart, `*` on every bucket     | None                                                                                  |

- Rows [05], [06], and [08] rest on the upload contract of section 03.2, the uploads past 100 MB multipart under the one environment shape that bounds them
- Row [06]'s signed playback at a cached host is a CDN token, which the media category holds and this topic does not

### [03.9]-[A_COMPANY_THAT_BREAKS_IT]

The central assumption is that every address a browser meets sits on a zone the backend states. A white-label product (`coverage.md` 01.2 at its enterprise tier) serves each tenant's assets at `assets.<tenant domain>`, a domain the tenant owns and adds at run time:
- Its browser uploads from `app.<tenant domain>` pass, since the one rule of `*` names no origin
- Its public bucket serves at `<host>.<zone>` and nowhere else, and a tenant's domain is data its app writes, which no definition holds
- What serves it is a hostname per tenant at the zone's vendor (Cloudflare for SaaS custom hostnames) written by app code at run time, a category of its own outside this topic, and the bucket's form stays unchanged beneath it

The second assumption is that governance retention is the lock a company needs. A broker-dealer keeping records under SEC rule 17a-4 needs storage no one, its own administrator included, can alter before the period ends:
- Governance lets the engine's admin key delete a retired source and R2's rules be removed by a token that edits bucket configuration, so `lock` meets the ledger of `coverage.md` 01.4 and not that rule
- B2 and SeaweedFS hold `compliance` mode (`b2/templates.go:300`, `ErrComplianceModeActive` of `s3api_object_retention.go:32`), and R2 holds no mode its own administrator cannot remove, so compliance would be refused under R2 and would hold a retired source's bytes, billed, until the period ends
- What serves it is a second value of `lock` naming compliance, accepted only once such a company is in the ten, with R2's refusal its cost

## [04]-[MEMBERS_AND_VENDORS]

| [INDEX] | [CONCERN]      | [MEMBER_OR_VENDOR] | [RELEASE]                          | [LICENSE]  | [MEASURED_HERE]                                                                               |
| :-----: | :------------- | :----------------- | :--------------------------------- | :--------- | :-------------------------------------------------------------------------------------------- |
|  [01]   | Object storage | SeaweedFS          | 4.55, 2026-11-23                   | Apache-2.0 | 75 MiB working set, 156 MiB RSS with two buckets; 183 and 269 MiB after 600 objects of 100 kB |
|  [02]   | Object storage | RustFS             | 1.0.6; 1.0.7-preview.1, 2026-11-25 | Apache-2.0 | 17.7 MiB working set idle, no bucket                                                          |
|  [03]   | Proxy          | Traefik            | v3.8.0, 2026-11-23                 | MIT        | 19 MiB with both hosts                                                                        |
|  [04]   | Copy of a move | rclone             | v1.76.0, 2026-11-06                | MIT        | Not run                                                                                       |
|  [05]   | Hosted         | Cloudflare R2      | Provider v5.29.0, 2026-11-11       | Service    | Trial [04]: object calls presigned pass, bucket calls presigned 400                           |
|  [06]   | Hosted         | Backblaze B2       | Provider v0.14.1, 2026-10-23       | Service    | Trial [04]: object calls presigned pass, conditional writes 501                               |

- `research/delivery.md` section 04 measured `weed server` at 368 to 547 MiB under its own load; SeaweedFS grows seven volumes per bucket on its first write (`/data` held `1` to `7` and `api-files_10` onward), so memory rises with buckets and objects
- RustFS's figure holds no bucket and no object, and is no comparison under load
- `weed server -s3` serves an Iceberg REST catalog on 8181 by default (`-s3.port.iceberg`), where its wiki says it stays off
- SeaweedFS's image exposes no 8181

Cost to the shop with no money:
- R2, the day-one form: $0 to 10 GB-month, 1 million writes, and 10 million reads a month, egress free (`r2/pricing/`, 2026-10-30), no memory on the machine, and the one step a person already takes for the backend's state, buying R2 in the dashboard before any token exists
- SeaweedFS in its place: $0 and no sign-up, the memory of row [01] on the machine
- B2 as the backup target: $6.95 per TB-month past 10 GB free, operations free, egress free to Cloudflare and 3 times the stored data elsewhere, and a sign-up; held as a request form under the owner's option (b), it costs a payment history before its first public bucket
- R2 past its free tier costs $15 per TB-month against B2's $6.95 (`r2/pricing/`), the price of keeping B2 to `backup`
- `lock` costs the bytes it keeps: under SeaweedFS and B2 an overwrite inside the lock stores both versions until it ends, and R2 refuses the overwrite instead

## [05]-[QUESTIONS]

| [INDEX] | [QUESTION]                                                   | [ANSWER]                                                                                    |
| :-----: | :----------------------------------------------------------- | :------------------------------------------------------------------------------------------ |
|  [01]   | What `public` gives under SeaweedFS                          | `PUBLIC_URL` on the zone through the proxy, anonymous reads alone (trial rows [06] to [09]) |
|  [02]   | Whether R2 refuses `public` (decision [531])                 | No: a custom domain on the zone serves it, by API and Terraform                             |
|  [03]   | Whether B2 holds `public`                                    | Yes: `allPublic`, served at the zone through a proxied record and a rewrite rule            |
|  [04]   | Where a browser sends a presigned request                    | `ENDPOINT`, one address for app and browser on every form                                   |
|  [05]   | Whether `cors` belongs in an app row                         | No: one rule of `*` serves every origin, and a presigned URL holds its own authority        |
|  [06]   | What `expire` misses                                         | Unfinished multipart uploads, now a derived 7-day rule in every bucket's rule list          |
|  [07]   | What `versions` kept                                         | A version id no copy can set (S3 `PutObject` returns it), so `lock` replaces it             |
|  [08]   | How two apps share a bucket                                  | A named bucket, as a named queue                                                            |
|  [09]   | What a move keeps                                            | Section 03.6: everything at the fence, writes refused through the window                    |
|  [10]   | Whether a bucket meets the sharing rule                      | Not for disk between buckets of one server, nor caps of one account; section 03.7           |
|  [11]   | Whether hosts sit two labels under the zone                  | No: Universal SSL covers first-level names alone, so every host is one label under the zone |
|  [12]   | Whether a form refuses a bucket option                       | No: every form holds `public`, `expire`, and `lock`, so forms stay per category             |
|  [13]   | Whether a public URL stays fresh                             | As fresh as the object's own `Cache-Control`, on every form                                 |
|  [14]   | Whether Cache Rules bypass an object with no `Cache-Control` | Yes: edge TTL `bypass_by_default` (`cache/how-to/cache-rules/settings/`)                    |

- Row [12] answers second round F9 for buckets: the resolver selecting hosted forms by category (`crates/resolver/src/parts.rs:87-104`) leaves no bucket refused once `versions` leaves, so a form per instance waits for a category whose forms differ in what they hold, which `research/shape-whole.md` owns

Owner's choice, since the price of a stored terabyte decides it against `BRIEF.md` decision [70]:
- (a), recommended: B2 serves `backup` alone and R2 or SeaweedFS every request bucket; cost $15 per TB-month at R2 against $6.95 at B2 past their free 10 GB, so $8.05 per TB-month for a company that would have stored request buckets at B2, and B2's public-host rewrite, native CORS, and lock rows of this file leave
- (b): B2 stays a request form with a plan caveat beside each bucket; cost an app that sends `If-None-Match` or `If-Match` moves code on a move to B2, which decision [70] calls a gap

Questions that stay open, each with what closes it:
- B2 serving `<PUBLIC_URL>/<key>` with native CORS rules through the rewrite rule under SSL mode Full (strict): one bucket of `allPublic` on a signed-in account
- R2 attaching a custom domain over a present record, and how long `status.ssl` takes to read `active`: one `POST …/domains/custom` on a host with a record, then polled
- R2 and B2 serving a presigned `UploadPart` from a browser origin under the one rule: one three-part upload against each
- R2 bucket locks on the free plan, and B2 refusing a plain `DELETE` of a locked key to an app key with no `deleteFiles`: one rule and one key on each account (`research/shape-whole.md` section 05.3 row [14] owns R2's half)
- SeaweedFS's lifecycle applying `NoncurrentVersionExpiration` of 1 day and `ExpiredObjectDeleteMarker` on a locked bucket, and returning to a version its retention refused once that retention ends: one pass of `s3.lifecycle.run-shard` a day after a 1-day lock, and the same on B2 under option (b)
- R2 and B2 taking a browser's presigned `PUT` with no checksum into a locked bucket, and R2 taking `AllowedHeaders: ["*"]`: one `PUT` and one `PutBucketCors` with a preflight on each
- Window of a fenced move: step 4's diff and the release timed on a bucket of 10,000 objects with writes running, read from the apps' 403 count
- `HTTPRoute` `ReplacePrefixMatch` of `/` to `/<bucket>/` under Traefik's Gateway provider: one route in K3s v1.37.2
- `-volume.minFreeSpace`'s reserve: a fill of a small disk holding SeaweedFS and PostgreSQL, PostgreSQL's writes read after SeaweedFS turns read-only

## [06]-[DRAFTED_ROWS]

Rows in the form of `DESIGN.md` section 16:

> | [new-1] | `public: true` of a bucket serves an anonymous `GET` and `HEAD` of each object at `<PUBLIC_URL>/<key>`, a listing and every write staying signed, and the bucket's record holds `PUBLIC_URL`: `https://<host>.<zone>`, the host a named bucket's name or `<app>-<key>` in kebab case, an environment's `label` adding `-<label>` as to every derived host, replaced by a `route(<bucket>, { subdomain })`, and a host equal to a route's or a derived host's refused by name; a host the bucket served before stays an alias serving it until `zirbana delete <host>`; under SeaweedFS a policy of `Principal: *` and `s3:GetObject` with a proxy router that matches `GET`, `HEAD`, and `OPTIONS` on each host of the set and adds the prefix `/<bucket>`, under R2 a `cloudflare_r2_custom_domain` per host, under B2 `bucket_type = "allPublic"` behind a record per host proxied whatever the route form and a rewrite rule to `/file/<bucket>`, and under `local` `http://127.0.0.1:<port>/<bucket>`; each public host behind Cloudflare takes a Cache Rule of edge TTL `bypass_by_default`, so `PUBLIC_URL` is as fresh as each object's own `Cache-Control` on every form; a public bucket in an environment with no zone, or under R2 or B2 with a zone not at Cloudflare, is refused by name; replaces decision [465] and the `public` half of [531] | Anonymous reads through the prefixed router answered 200 and a listing and writes 403 or 404 (trial, 2026-11-25), R2 serves public reads by custom domain alone, keeps listing private, and serves one bucket at several domains (`r2/buckets/public-buckets/`, 2026-11-12), B2 serves no custom host and its guide fronts it with a proxied CNAME and a rewrite (2026-06-26), Universal SSL covers first-level names alone, Cache Rules hold "Use cache control-header if present, bypass cache if not" (`cache/how-to/cache-rules/settings/`, 2026-10-15), and an address on the backend's own zone that keeps every earlier host survives a move and a rename, so a URL a row stored stays valid (second round F6, 2026-11-25) |

> | [new-2] | A bucket's `ENDPOINT` is the one address its app and a browser both reach: in an environment with a zone, `https://s3.<zone>` (`s3-<label>` under a `label`), a DNS-only record listing each proxy with a public address, with a publicly trusted DNS-01 certificate under every route form, whose proxy routes each bucket share's path prefix alone to the instance's S3 port, each machine's CoreDNS, and K3s's through `coredns-custom` under a cluster, answering the name with a proxy's private address, and a Tunnel route only where the environment holds no public address from its first apply, whose plan states a single `PUT` of at most 100 MB from then on; under R2 the account's S3 endpoint, `<account>.<jurisdiction>.r2.cloudflarestorage.com` for a bucket with a jurisdiction; under B2 the region's S3 endpoint; under `local` the loopback port; with no zone the private address of decision [334]; every form serves one upload contract, a presigned `PUT`, or the server's `CreateMultipartUpload`, presigned `UploadPart` `PUT`s, and the server's `CompleteMultipartUpload`, with no browser `POST`, its object calls `PUT`, `GET`, `HEAD`, plain `DELETE`, and a listing, with no tagging and no version id, decision [281]'s policy dropping tagging, and R2's one write per second per key stated by the plan; amends decisions [281], [334], and [465] | A presign for a private host failed at the public one with `SignatureDoesNotMatch`, while signed calls, presigned `PUT`, `GET`, and a three-part multipart upload, and preflights through the proxy answered 200 and `/` answered 404 (trial and second round, 2026-11-25); SeaweedFS 4.55 verifies against forwarded hosts (`weed/s3api/auth_signature_v4.go:1047-1130`); R2 presigns `GET`, `HEAD`, `PUT`, and `DELETE` alone and answers a jurisdiction's bucket at its own endpoint (`r2/api/s3/presigned-urls/`, `r2/reference/data-location/`, 2026-08-19); R2 implements no object tagging (`r2/api/s3/api/`) and holds one write per second per key (`r2/platform/limits/`); a proxied request holds 100 MB on the Free and Pro plans (second round F4) |

> | [new-3] | A bucket takes no `cors`: every bucket on every form, `local` included, holds one rule allowing `GET`, `HEAD`, and `PUT` from `*`, every request header, `ETag` exposed, and a max age of 3600 seconds, written at its creation and read back by each plan; under B2 the rule is native and names `s3_get`, `s3_head`, `s3_put`, and `b2_download_file_by_name`; each copy of an `each` environment takes buckets of its own removed with it, and `plan` refuses a bucket past B2's 100 per account; replaces decision [466] and amends decision [265]'s reason | A presigned URL's signature is its whole authority and a browser sends no credential under `Access-Control-Allow-Origin: *` (WHATWG Fetch), so an origin list refuses only a page holding the URL; origins customers add at run time sit in no definition; a presigned `PUT` from an origin no route states answered 200 with `ETag` exposed, and preflights of `DELETE` and `POST` answered with no `Allow-Methods` (trial, 2026-11-25); B2 holds 100 rules under 1,000 bytes each and takes `*` as a rule's only origin (`docs/cloud-storage-cross-origin-resource-sharing-rules`, 2025-07-17) (second round F5) |

> | [new-4] | Every bucket's rule list expires an unfinished multipart upload 7 days after it starts, written beside any `expire` rule; `expire: N` makes each key unreadable N days after its write on every form, B2 deleting its hidden bytes a day later and noncurrent and hidden versions under `lock` leaving a day after their own retention ends, and `expire` shorter than `lock` is refused at check by name; `expire` stays one value per request, a second lifetime being a second request; amends decision [467] | R2 sets that rule on each new bucket and `cloudflare_r2_bucket_lifecycle` replaces the whole list (`internal/services/r2_bucket_lifecycle/schema.go:47` at `v5.29.0`), B2's `days_from_starting_to_canceling_unfinished_large_files` holds it with no default, an upload a browser abandons is stored and billed until a rule removes it, B2 keeps every version and deletes a hidden one no sooner than a day (`docs/cloud-storage-lifecycle-rules`, 2026-02-05), and R2's lock rules take precedence over lifecycle rules (`r2/buckets/bucket-locks/`, 2026-10-28) (second round F3) |

> | [new-5] | Self-hosted members take a bucket's options through S3 calls of decisions [464] and [544], and hosted forms through their Terraform resources alone: R2 `cloudflare_r2_bucket_cors`, `cloudflare_r2_bucket_lifecycle`, `cloudflare_r2_bucket_lock`, `cloudflare_r2_custom_domain`, and `cloudflare_account_token`; B2, under the owner's option (b) of section 05 alone, `bucket_type`, native `cors_rules`, `lifecycle_rules`, and `file_lock_configuration` of `b2_bucket`, every bucket made with file lock on and retention `none` until `lock`, `days_from_hiding_to_deleting` 1, and `b2_application_key` with `bucket_ids`; every form holds every option of `bucket`, so bucket options take no `forms` role of decision [542], decision [543]'s bucket variants of `Field` leave, and no bucket option is refused as `Unhonored`, `public` with no zone and `expire` shorter than `lock` being refused at check at their paths; a change R2's provider makes by replacing a bucket (`jurisdiction`) is a move of row [new-7]; amends decisions [464], [531], [542], and [543], and replaces open-rows-8 [new-4] | `BRIEF.md` decision [18] runs vendor resources through OpenTofu, the providers at `v5.29.0` and `v0.14.1` type each option, R2 answered 400 to a presigned `CreateBucket` and to presigned reads of versioning, CORS, and lifecycle and B2 501 to a presigned `CreateBucket` (trial [04], 2026-11-25), `days_from_hiding_to_deleting` governs every noncurrent version (`b2/templates.go:342-346`), `is_file_lock_enabled` is `ForceNew` (`b2/templates.go:266-275`) while B2 turns file lock on for an existing bucket and never off (`apidocs/b2-update-bucket`), and R2's jurisdiction cannot change after creation (`r2/reference/data-location/`, 2026-08-19) |

> | [new-6] | `bucket(name, {...})` names a bucket the backend owns, which every app passing that value reads and writes, as a named queue is shared; each need of a bucket takes a key of its own: an IAM user per need under SeaweedFS, a token scoped to its bucket under R2, a `b2_application_key` with `bucket_ids` under B2; a vendor bucket's name is `<backend>-<environment>-<key>` cut to 56 characters of lowercase letters, digits, and hyphens, then `-` and 6 random hexadecimal digits, recorded at its first apply; amends decisions [281], [188], and [525] | Upload, transcode, and thumbnail apps of `coverage.md` 01.6 write and read one bucket, which an unnamed request private to its app cannot serve, `positional: ["name"]` is the queue's builder form already, B2 keys take a `bucketIds` list (`apidocs/b2-create-key`, 2026-09-11), and B2 names are global with 6 to 63 characters and R2's per account with 3 to 63 (`docs/cloud-storage-buckets`, `r2/buckets/create-buckets/`) (second round F9) |

> | [new-7] | A change of a bucket's form, instance, or jurisdiction is a move the plan derives and shows under `research/shape-whole.md` [new-5]: the engine records source, target, and phase first, creates the target with its options and keys, records the source's listing of `ETag` and size as a manifest and copies it with `rclone copy --files-from` while apps write, fences the source (under SeaweedFS each key's policy turned read and list, under R2 each token's policy turned Object Read in place, under a B2 source each key deleted), copies each key the fenced listing holds new or with another `ETag` or size and deletes at the target each key it no longer holds, verifies the target's keys and sizes, releases every app holding the bucket with the target's values, moves each public host once a probe of the target answers, and retires the source read-only until `zirbana delete`, which a source holding locked versions refuses until the last retention ends; a revert while unfinished is refused by name; the plan states the window of refused writes, that a B2 source refuses reads too, and that expiry and lock clocks restart at the copy; amends `research/growth.md` [new-14] | `rclone copy` deletes nothing at its target and its `--update` and `sync` passed an equal-size change inside the time tolerance (`fs/operations/operations.go:1695-1762` at `v1.76.0`, second round F1), an overwrite inside one second kept `LastModified` and changed `ETag`, and a read-and-list policy refused writes, deletes, open multipart uploads, and presigned URLs made before it while reads passed (trial, 2026-11-25); `policies` of `cloudflare_account_token` changes in place (`internal/services/account_token/schema.go:70`) and every attribute of `b2_application_key` is `ForceNew` |

> | [new-8] | SeaweedFS runs with `-volume.minFreeSpace` raised from its 1% to the machine's reserve, which bounds SeaweedFS against the machine's other writers alone; every bucket of one instance shares its disk, memory, and restore point, and every bucket of one vendor account its caps and API limits, with no bound per bucket, the plan naming each sharing request and each account as one failure domain, and `instance(bucket, '<name>', { serves })` splitting an instance's buckets; amends decision [265] | `-volume.minFreeSpace` turns every volume read-only on low disk and allots no bucket a share (`weed/command/server.go:73-74`, `:545`), a bucket quota needs a size no row states (`research/work-model.md` section 05.9), and B2's caps and R2's API limits are per account (second round F7) |

> | [new-9] | `lock` of a bucket is a time of decision [102] in whole days during which no app key deletes what each write stored, in governance mode on every form: under SeaweedFS a bucket made with object lock and versioning, a default `GOVERNANCE` retention of N days, and `NoncurrentVersionExpiration` of 1 day, each version's retention holding it to its end; under R2 a `cloudflare_r2_bucket_lock` rule of condition `Age` N days over prefix `""`; under B2 `default_retention` of mode `governance` and N days; each need's key holds no delete (a SeaweedFS policy with no `s3:DeleteObject`, a B2 key with no `deleteFiles`), so an object leaves only by `expire`; an overwrite answers 409 under R2 and makes a new current version under SeaweedFS and B2, the locked one kept, so an app writes each key once, the plan states it beside each `lock` bucket, and the daily lifecycle pass alerts on a locked key holding a second version; `zirbana delete` of a retired source holding locked versions is refused until the last retention ends; `versions` leaves, with decision [468]; replaces decision [468] and the `versions` half of decisions [464] and [531] | S3 assigns a version id on upload and no copy sets one (`API_PutObject`), so an app holding one breaks on the first move (second round F2), and R2 holds no versioning; SeaweedFS 4.55 kept a locked version through an overwrite and a plain delete, refused its delete to the app and the admin key, passed it with the bypass header, took a lock on an existing bucket once versioning was on, refused a plain delete to a key with no `s3:DeleteObject`, and refused suspending versioning on a lock bucket with 409 (trials, 2026-11-25; `weed/s3api/s3api_object_retention.go:666-680`); B2 needs `deleteFiles` for a delete by name (`docs/cloud-storage-s3-compatible-app-keys`); R2 refuses a locked object's overwrite and delete with 409 (`r2/buckets/bucket-locks/`, 2026-10-28); B2 holds `governance` and `compliance` (`b2/templates.go:295-321`) |

## [07]-[CHANGES]

Lines of `SHAPE.md` at `BASE`:
- 176: `files: bucket({ public: true, expire: '30d' })`, the `cors` and `versions` values gone, and a ledger's `bucket({ lock: '2557d' })` beside it where the sketch shows one
- 221: `bucket` takes a name, `public`, `expire`, and `lock`
- 222: `public: true` reads each object at `PUBLIC_URL` with its key appended, as fresh as the object's own `Cache-Control`
- 223: `cors` leaves the sentence; `expire` is a time in whole days after which an object is deleted, and `lock` a time in whole days during which no app key deletes or replaces what a write stored, each key written once
- 224: the line leaves, since every form holds every option of `bucket`, and a new line states the upload contract of section 03.2 with conditional writes outside it
- 337: a route's target is a process, a container, or a public bucket, and a public bucket's earlier host stays an alias
- 443: `bucket` requests give `ENDPOINT`, `REGION`, `BUCKET`, `ACCESS_KEY_ID`, `SECRET_ACCESS_KEY`, and `PUBLIC_URL` where public
- 669: "no field needs a reserved word" fails for `public` and `lock`, C# keywords its builder's named arguments spell `@public` and `@lock`, as `research/shape-whole.md` section 02.5 already spells `from` as Python's `from_`; the line takes the generator's escape of each keyword

Lines of `research/shape-whole.md` at `HEAD`:
- 03.1 row [06], "the last with CORS of each route origin": "the last with one CORS rule of `*`", and 03.2 row [05], "Bucket CORS and the environment's own origins": the row leaves, since the rule is a constant and no join
- 02.1's reason for `cloudflare.r2()`, "browser uploads need a public host", leaves, since row [new-2] gives SeaweedFS that host; R2 on day one rests on SeaweedFS's memory and R2's free tier alone
- 02.1 and 02.2 name a machine vendor the owner removed on 2026-11-25, which this file replaces with `ssh({ host, user })`; that file's own rows are its writer's

Lines of `research/delivery.md`, uncommitted: [new-11] and its section 05 give a preview copy one bucket `<backend>-preview-<number>`, where this file gives a copy a bucket per request, which holds, since apps' requests stay separate buckets in production

Decisions this file amends or replaces, each named in its row: [188], [265], [281], [334], [464] to [468], [525], [531], [542], and [543]; [468] leaves whole with `versions`, and bucket options take no `forms` role of [542], since every form holds each

Landed code and tests:
- `crates/document/src/app.rs:129-136`: `cors` and its `Origin` import leave `Objects`, `versions: bool` becomes `lock: Option<Days> = None` with its doc naming decision [new-9], `name: Option<Name>` joins it, and the builder's `positional` becomes `["name"]`
- `crates/types/src/identity.rs:54-73`, `crates/types/src/lib.rs:12`, `crates/types/src/refusal.rs:228`: `Origin`, its validator, and `Rule::Origin` leave
- `crates/types/src/refusal.rs`: decision [543]'s bucket variants of `Field` leave unbuilt, and `public` with no zone and `expire` shorter than `lock` are refused at check at their paths
- Decision [281]'s policy drops `s3:GetObjectTagging` and `s3:PutObjectTagging`, and under `lock` `s3:DeleteObject`, where `crates` writes it
- `tests/src/apps.rs:90`, `:300`, `:303`, `:304`, `:316-340`, `:517`: cases of `cors`, `Origin`, and `versions` leave; cases of a named bucket, of two apps passing it, of `lock` in whole days, of `lock` of `null`, and of `expire` shorter than `lock` join
- `tests/fixtures/definitions/portfolio/backend.ts`, `backend.py`, `document.json`, and `tests/fixtures/resources/portfolio/resources.ts`: `cors` and `versions` leave
- `packages/javascript/zirbana/src/generated/zirbana.ts` and `packages/python/zirbana/python/zirbana/_generated/__init__.py`: regenerated

## [08]-[PHASE]

| [INDEX] | [PHASE] | [SLICE]                                                                                | [WAITS_ON]                               |
| :-----: | :------ | :------------------------------------------------------------------------------------- | :--------------------------------------- |
|  [01]   | [06]    | S8: named bucket, no `cors`, `lock` for `versions`, the one CORS rule, the abort rule  | Rows [new-3], [new-4], [new-6], [new-9]  |
|  [02]   | [06]    | S8's live case: trial rows [A1] to [E3] and the lifecycle pass over a locked bucket    | Slice [01]                               |
|  [03]   | [06]    | S10: `PUBLIC_URL` in each language's record where public                               | Slice [01]                               |
|  [04]   | [07]    | S12: the S3 host and public hosts with aliases on every proxy, CoreDNS lines           | S12's routes, S19's CoreDNS, row [new-2] |
|  [05]   | [07]    | S11: `-volume.minFreeSpace`                                                            | The fill trial of section 05             |
|  [06]   | [07]    | S20: a fenced move between instances, its manifest, and the window trial of section 05 | S20, slice [04]                          |
|  [07]   | [08]    | S11 of `research/delivery.md`: a preview copy's own buckets                            | Slice [04]                               |
|  [08]   | [10]    | R2's bucket form through its Terraform resources, B2's under option (b)                | The B2, R2 domain, and part trials       |
|  [09]   | [11]    | `HTTPRoute`s, `coredns-custom`, and the lifecycle `CronJob` on the S3 gRPC port        | Phase [11]'s Gateway, the rewrite trial  |

- Open row [192] of `STANDARD.md` section 08 narrows to `replicas` alone, and row [169] closes for vendors, since trial [04] showed bucket calls refused presigned and hosted forms leave S3 option calls, keeping SeaweedFS's presigned calls under decision [544]

## [09]-[SECOND_ROUND]

Round one, by a fresh reader with runs of its own on SeaweedFS 4.55 behind Traefik v3.8.0 and `rclone` v1.76.0, returned `fix`:
- Overturned: hosts two labels under the zone, since Universal SSL covers first-level names alone
- Corrected: B2's hidden days under a versioned `expire`, R2's default abort rule replaced by any rule list, `--ignore-existing` dropping an overwrite, `-volume.minFreeSpace`'s 1% default, decision [18] being `BRIEF.md`'s
- Added: a Cache Rule, a preview copy's own buckets, B2's 100-bucket refusal, K3s's `coredns-custom`, the Tunnel's 100 MB body, the S3 host's trusted certificate under `cloudflare.proxy()`, B2's record proxied under every route form

Round two, by `codex` (`research/behind/second-round-bucket-options.md`), returned `overturn`, finding by finding:

| [INDEX] | [FINDING]                                      | [OUTCOME]                                                                                                                       |
| :-----: | :--------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------ |
|  [01]   | F1: three passes lose deletes and overwrites   | Landed: a write fence, the engine's manifest by `ETag`, `rclone` as transfer alone (trial [B], [C])                             |
|  [02]   | F2: a versioned copy loses ids and markers     | Landed past its text: `versions` leaves for `lock`, so no app holds an id a move breaks                                         |
|  [03]   | F3: B2 lifecycle against `expire` and versions | Landed: `expire` means one thing per form, `lock` sets B2's hidden days, [468] leaves with `versions`                           |
|  [04]   | F4: Tunnel body limit, R2 jurisdiction         | Landed: the S3 host never moves behind a Tunnel, one upload contract, a jurisdiction's endpoint                                 |
|  [05]   | F5: routes miss runtime origins, B2 rule limit | Landed past its text: one rule of `*`, since a presigned URL holds its own authority                                            |
|  [06]   | F6: renamed host, R2 cutover gap, staleness    | Landed: aliases, the source serving until a probe answers, freshness by `Cache-Control`; R2's gap open                          |
|  [07]   | F7: vendor accounts share caps                 | Landed: row [05] of section 03.7 reads `In part`, [new-8] names accounts                                                        |
|  [08]   | F8: StatefulSet recovery, lifecycle gRPC       | Landed: recovery is the backup, the `CronJob` names the S3 gRPC port; F8's lock on mutable state is `research/shape-whole.md`'s |
|  [09]   | F9: forms per category, name bounds            | Landed for names; refused for forms per instance, since every form holds every option once `lock` replaces `versions`           |

Its STANDARD rows: [169] narrows as section 08 states, [192] as section 08 states, and [194]'s replacement text is the directing session's, since that row spans every category.

### [09.1]-[THIRD_ROUND]

A fresh Opus reader, given this draft and the purpose alone, rebuilt it with runs of its own on SeaweedFS 4.55 and returned `fix`: the named bucket, one `ENDPOINT`, the one rule of `*`, `PUBLIC_URL` with aliases, and the fenced move stood against its strongest alternatives, among them a suspended version, an `s3:if-none-match` condition, and continuous replication. Its findings:

| [INDEX] | [FINDING]                                                           | [OUTCOME]                                                                                                |
| :-----: | :------------------------------------------------------------------ | :------------------------------------------------------------------------------------------------------- |
|  [01]   | `lock` held on R2 alone: SeaweedFS let an app key overwrite, delete | Landed: no delete for a need's key under `lock`, overwrite stated per form, an alert on a second version |
|  [02]   | "Price alone": tagging, conditional writes, R2's key rate differ    | Landed: one object contract with no tagging or version id, [281] drops tagging                           |
|  [03]   | B2 as a request form breaks conditional writes on growth            | Landed as option (a), B2 for `backup` alone, with option (b) and each cost in section 05                 |
|  [04]   | `lock` under B2 a move from a provider's `ForceNew` alone           | Landed: every B2 bucket made with file lock on, `lock` in place                                          |
|  [05]   | Retired source's delete stated two ways                             | Landed: `zirbana delete` refused until the last retention ends                                           |
|  [06]   | Noncurrent and hidden days of N keep bytes past `expire`            | Landed as days of 1, conditional on the lifecycle run of section 05                                      |
|  [07]   | Day-one state at R2 and backup at B2 left out of the sketch         | Landed: both sketches state `forms` and `backup`, cost lines corrected                                   |
|  [08]   | `research/shape-whole.md` states CORS from routes                   | Landed in section 07                                                                                     |
|  [09]   | `research/delivery.md` gives a copy one bucket                      | Landed in section 07, this file's form holding                                                           |
|  [10]   | Bucket `forms` role and `Field` variants state nothing              | Landed: neither is built                                                                                 |

Its runs, in `<scratchpad>/agents/second-round-bucket-options-3/trial/`: suspending versioning on a lock bucket answered 409, a key with no `s3:DeleteObject` was refused a plain delete with the object readable and allowed an overwrite, `If-None-Match: *` answered 412 on a present key and 200 on an absent one, tagging answered 200 to an app key, and an unchecksummed presigned `PUT` into a lock bucket answered 200 with `GOVERNANCE` retained. Refused: none.

## [10]-[UNVERIFIED]

- Unverified: whether R2's dashboard purchase is the only person's step before a token, which a new account's first `wrangler r2 bucket create` settles
- Unverified: a token scoped to one R2 bucket made through `cloudflare_account_token` and narrowed to Object Read in place with its S3 key pair still signing reads, which one apply and one change of its `policies` settle; R2 documents programmatic bucket-scoped tokens (`r2/api/tokens/`, 2026-10-01) and not the change in place
- Unverified: B2 refusing a plain `DELETE` to a key with no `deleteFiles`, which Backblaze documents and no run tried, and the fence's 403 on B2 after a key's removal, which one key of each on a B2 bucket settles
- Unverified: R2's lack of object tagging and its per-key write rate, read from Cloudflare's pages by the third round and not run here, which one `PutObjectTagging` and two writes to one key inside a second settle
- Unverified: RustFS 1.0.6 holding object lock, which `rustfs/src` at tag `1.0.6` read, then trial rows [D1] to [E3] against it, settle
