# [BUCKET_OPTIONS]

Design of a bucket's options and addresses as one form across every form of object storage: what `public`, `cors`, `expire`, and `versions` of a `bucket` request give a consumer under SeaweedFS on one machine, on several, in a cluster, under Cloudflare R2, and under Backblaze B2, the address a browser reads a public object at and sends a presigned request to, and what a bucket keeps when it moves between forms. Specs and code were read at `BASE` `6b4f043` through `git show`, and `research/behind/open-rows-8.md`, committed after it in `9e2abd3`, at `HEAD`; no file `READS` names was being written at the start or before the second round, and `research/shape-whole.md` changed after `BASE`, so its forms of names and of the definition are taken at `HEAD` `4075e72`. SeaweedFS was read at tag `4.55` and the Cloudflare and Backblaze Terraform providers at `v5.29.0` and `v0.14.1` through the GitHub API, and vendor pages on 2026-11-25 by one research agent whose notes sit at `<scratchpad>/agents/design-bucket-address/vendors/facts.md`. One trial ran on this Mac's Colima guest (Docker 29.5.2, 4 CPUs, 6 GiB) on 2026-11-25: SeaweedFS 4.55 under decisions [265] and [266] behind Traefik v3.8.0, probed by boto3 and `curl` 8.17.0, and RustFS 1.0.6 idle, in containers named `zirbana-trial-design-bucket-address-*`, each removed with its volumes, its scripts and output under `<scratchpad>/agents/design-bucket-address/trial/`. Rows of section 06 use `[new-N]`, and this file decides nothing.

## [01]-[TOPIC]

Every company of `research/coverage.md` holds object storage in its first year: receipts and statements a server writes, uploads a browser or a phone sends straight to the store, and images, renditions, or firmware anyone reads by address. Three facts decide the form. A presigned request is signed for one host, so the address app code signs against must be the address the browser reaches, which no self-hosted form gives today (decision [334] hands a private `http://<host>:<port>`). A public object is read at an address users see and other rows store, so that address must survive a move from SeaweedFS to a vendor. A browser's origin is a route the environment already states, so an app row that lists origins repeats a fact and breaks at the next environment. The form below gives every bucket one `ENDPOINT` that app code and browsers both reach, gives a public bucket one `PUBLIC_URL` on the backend's own zone under every form, derives CORS from routes, and keeps `public`, `expire`, and `versions` as the three facts no other statement holds.

## [02]-[WHAT_A_CONSUMER_WRITES]

A shop with three people and no money: `api` in Node takes orders and signs uploads, `render` in Python makes thumbnails, product images are public, invoices keep each version, and a browser's raw uploads expire after a day. App files, identical at every size:

```typescript
// apps/api/app.ts
import { app, bucket, node, postgres, queue } from 'zirbana';

export const images = bucket('images', { public: true });
export const thumbs = queue('thumbs');

export const api = app('api', node('./apps/api'), {
    needs: { db: postgres({ structure: './sql' }), images, thumbs, invoices: bucket({ versions: true }), uploads: bucket({ expire: '1d' }) },
    processes: { web: { entry: 'dist/server.js', port: 3000 } },
});

// apps/render/app.ts
import { app, python } from 'zirbana';
import { images, thumbs } from '../api/app.ts';

export const render = app('render', python('./apps/render'), { needs: { images, thumbs } });
```

No money, one machine, SeaweedFS by default:

```typescript
// backend.ts, in the form of `research/shape-whole.md` section 02.1
export default backend('shop', {
    network: tailscale.tailnet(),
    apps: [api, render],
    environments: [environment('production', {
        zone: cloudflare.zone('shop.example'),
        machines: [machine('one', hetzner.server({ size: 'cpx22', region: 'hel1' }))],
        routes: [route(api.processes.web)],
    })],
});
```

Fifty people, three machines in a cluster, buckets at Backblaze, product images at a name the shop chose. Lines marked `+` are added:

```typescript
    environments: [environment('production', {
        zone: cloudflare.zone('shop.example'),
        machines: ['one', 'two', 'three'].map(box),                        // ~
        scheduling: 'cluster',                                             // +
        forms: [backblaze.b2()],                                           // +
        routes: [route(api.processes.web), route(images, { subdomain: 'cdn' })], // ~
    })],
```

What the difference holds:
- No app row changes: `api` and `render` read `ENDPOINT`, `REGION`, `BUCKET`, the key pair, and `images`'s `PUBLIC_URL` from their record, which the move rewrites
- `route(images, { subdomain: 'cdn' })` is the one optional line, and only because the shop chose a name users see; without it the public address stays `images.shop.example`
- `forms: [cloudflare.r2()]` in place of B2 is refused by name, since `invoices` states `versions: true` and R2 holds no versioning; the refusal names `backblaze.b2()` and the self-hosted members, so the fix is an environment row
- `cors` appears nowhere: origins come from the environment's routes

Words the request holds after this design, and each fact it carries:

| [INDEX] | [WORD]     | [FACT]                                                                  | [DEFAULT] |
| :-----: | :--------- | :---------------------------------------------------------------------- | :-------- |
|  [01]   | Name       | A bucket the backend owns, which every app passing it reads and writes  | Private   |
|  [02]   | `public`   | Anyone reads each object by its address with no key                     | `false`   |
|  [03]   | `expire`   | Whole days after which each object, and each old version, is deleted    | Never     |
|  [04]   | `versions` | Each overwrite and delete keeps the old version, read by its version id | `false`   |

## [03]-[WHAT_THE_ENGINE_DOES]

### [03.1]-[FORMS]

Each option by form, as the engine sets it and as an app reads it:

| [INDEX] | [OPTION]          | [SEAWEEDFS]                                                                                       | [R2]                                                               | [B2]                                                                                                       |
| :-----: | :---------------- | :------------------------------------------------------------------------------------------------ | :----------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------- |
|  [01]   | `ENDPOINT`        | `https://s3.<zone>` through the proxy, `http://127.0.0.1:<port>` under `local`                    | `https://<account>.r2.cloudflarestorage.com`                       | `https://s3.<region>.backblazeb2.com`                                                                      |
|  [02]   | `public`          | Policy `Principal: *`, `s3:GetObject` on `<bucket>/*`; a host the proxy prefixes with `/<bucket>` | `cloudflare_r2_custom_domain` on the zone                          | `bucket_type = "allPublic"`; a proxied CNAME to `f00N.backblazeb2.com`, a rewrite rule to `/file/<bucket>` |
|  [03]   | `PUBLIC_URL`      | `https://<host>.<zone>`                                                                           | Same                                                               | Same                                                                                                       |
|  [04]   | CORS              | `PutBucketCors` of the derived rules                                                              | `cloudflare_r2_bucket_cors`                                        | Native `cors_rules` of `b2_bucket`, naming S3 operations and `b2_download_file_by_name`                    |
|  [05]   | `expire`          | Lifecycle rule, applied by the engine's `s3.lifecycle.run-shard` pass                             | `cloudflare_r2_bucket_lifecycle` `deleteObjectsTransition`         | `days_from_uploading_to_hiding = N`; `days_from_hiding_to_deleting` 1, or N under `versions: true`         |
|  [06]   | Unfinished upload | `AbortIncompleteMultipartUpload` after 7 days                                                     | `abort_multipart_uploads_transition` of 7 days, in every rule list | `days_from_starting_to_canceling_unfinished_large_files = 7`                                               |
|  [07]   | `versions`        | `PutBucketVersioning`                                                                             | Refused, naming the forms that hold it                             | Always on; `false` is `days_from_hiding_to_deleting = 1` on every name                                     |
|  [08]   | Key               | IAM user per need, policy on its bucket (decision [281])                                          | Token scoped to its bucket                                         | `b2_application_key` with `bucket_ids`                                                                     |

- Self-hosted members take S3 calls signed by the admin key, read back by each `Get` and set again where they differ (decision [464]); hosted forms take the vendor's Terraform resources, read back by `tofu plan`, since `BRIEF.md` decision [18] runs every vendor resource through OpenTofu and both providers type all four options as resource attributes (`cloudflare_r2_bucket_cors`, `cloudflare_r2_bucket_lifecycle`, `cloudflare_r2_custom_domain` at `v5.29.0`; `bucket_type`, `cors_rules`, `lifecycle_rules` of `b2_bucket` and `bucket_ids` of `b2_application_key` at `v0.14.1`)
- Open-rows-8 [new-4] sets B2's options by S3 calls; the B2 resource holds each of them, so its `PutBucketAcl` and lifecycle documents leave for one mechanism per form
- B2 rules set through `PutBucketCors` cover S3 operations alone, and the public host through Cloudflare reads by `b2_download_file_by_name`, so only native rules naming both serve one bucket (`docs/cloud-storage-cross-origin-resource-sharing-rules`, 2025-07-17)
- B2 serves no custom domain itself, and Backblaze's own guide fronts a public bucket with a proxied CNAME and a URL Rewrite Rule of `concat("/file/<bucket>", http.request.uri.path)` on Cloudflare's free plan, the rule keeping the host from reading another customer's public bucket (`docs/cloud-storage-deliver-public-backblaze-b2-content-through-cloudflare-cdn`, 2026-06-26), which the engine writes as a `cloudflare_ruleset` of phase `http_request_transform`
- Lifecycle values are positive days, so `days_from_hiding_to_deleting = 1` is the shortest B2 holds (`docs/cloud-storage-lifecycle-rules`, 2026-02-05), and it governs every version that is not current (`b2/templates.go:342-346` at `v0.14.1`), so under `versions: true` it takes `expire`'s N, else each old version would leave after a day
- Under B2 an expired object lives N days and one more hidden before its delete, and under `versions: false` an overwritten object stays readable by version id, and billed, for about a day
- `cloudflare_r2_bucket_lifecycle` holds the bucket's whole rule list (`internal/services/r2_bucket_lifecycle/schema.go:47` at `v5.29.0`), so an `expire` rule replaces R2's default abort rule of 7 days, and the engine writes that rule in every bucket's list
- Under `'cluster'` SeaweedFS runs as a StatefulSet, each host is an `HTTPRoute` of the environment's Gateway, the public host's prefix a `URLRewrite` filter of `ReplacePrefixMatch`, and the lifecycle pass a `CronJob` running `weed shell` against the master's Service
- RustFS takes SeaweedFS's column with no pass of its own (`research/behind/stores.md` O3), its enforcement in one container unverified

### [03.2]-[ADDRESSES]

One address for every caller of a bucket's API:
- With a zone, the proxy instance of each machine with a public address routes `s3.<zone>` to the instance's S3 port over the private network, matching each bucket share's path prefix and no other path, so `ListBuckets` and the IAM API at `/` answer 404 from the proxy
- Its DNS record stays DNS-only under every route form, since a proxied record would send each server's upload through the zone vendor's edge and its body limit
- Each machine's CoreDNS (`research/growth.md` [new-5]) answers that name with a proxy's private address, so a server's own calls stay on the private network under the same name and certificate
- Its certificate is publicly trusted and ordered by DNS-01 under every route form, since a browser reaches it with no edge in front, where routes under `cloudflare.proxy()` hold Origin CA certificates (`research/growth.md` [new-7])
- Under `'cluster'` pods resolve through K3s's CoreDNS (`research/growth.md` section 03.3 row [02]), which takes the same line through its `coredns-custom` ConfigMap
- Under a Cloudflare Tunnel no DNS-only record exists, so the S3 host is a Tunnel route, and a browser's single `PUT` past the 100 MB body a proxied request holds on the Free and Pro plans is refused, so a presigned upload past it is multipart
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
- Each public host behind Cloudflare takes a Cache Rule whose edge TTL follows the object's `Cache-Control` and bypasses the cache where none is set, so caching follows what an app's upload states on every form and an overwrite after a move to R2 is not served stale
- Cloudflare's CDN terms (updated 2026-09-28) let it limit a non-Enterprise zone that serves "video or a disproportionate percentage of pictures, audio files, or other large files" through its CDN without a paid service, R2 among the Developer Platform's, so the plan states that term beside each public bucket a proxied record serves from SeaweedFS or B2, and R2 alone serves video through that CDN within it

### [03.3]-[CORS]

Rules each bucket takes, derived:
- One rule of `GET`, `HEAD`, `PUT`, and `POST` from each route origin of its environment (`https://<host>` per route, preview copies each their own), every request header allowed, `ETag` exposed, `MaxAgeSeconds` 3600, as decision [466] sets one rule
- A public bucket adds one rule of `GET` and `HEAD` from `*`, since an object anyone fetches with no key gains nothing from an origin list
- Under `local` the engine writes no rule, and SeaweedFS's server-wide `-s3.allowedOrigins *` of decision [265] serves every bucket, since a developer's own command picks the origin of its dev server and no row states it
- SeaweedFS uses a bucket's own rules and falls back to the server-wide list only where the bucket holds none (`weed/s3api/cors/middleware.go:42-67`)
- R2 returns a bucket's CORS headers on its custom domains, and a cached object keeps old headers until its hostname's cache is purged (`r2/buckets/cors/`, 2026-09-23), so the engine purges a public host's cache when its rules change
- Each apply that adds, removes, or renames a route rewrites every bucket's rules of that environment, and each later plan reads them back
- Each copy of an `each` environment takes buckets of its own, `<backend>-<environment>-pr-<number>-<label>`, whose rules list that copy's origins alone and which leave with the copy, so a preview rewrites no other bucket's rules
- B2 holds 100 buckets per account (`docs/cloud-storage-buckets`), so `plan` refuses a bucket past it, printing how many fit, as `research/shape-whole.md` [new-16] refuses a copy past memory
- A preflight from a foreign origin at a public bucket answers 200 with the origin and no `Access-Control-Allow-Methods`, so a browser still refuses its `PUT` (second round's trial)

### [03.4]-[JOINS]

| [INDEX] | [JOIN]                                                                                        | [STATED_BY]                   |
| :-----: | :-------------------------------------------------------------------------------------------- | :---------------------------- |
|  [01]   | Bucket's CORS rules with every route origin of its environment                                | `routes`                      |
|  [02]   | `ENDPOINT` with the proxy's S3 host, its path prefixes, record, certificate, and CoreDNS line | The zone and the bucket share |
|  [03]   | Public host with the proxy's prefixed router, or R2's custom domain, or B2's proxied record   | `public` and the zone         |
|  [04]   | Bucket policy, public access type, or custom domain with `PUBLIC_URL` in each record          | `public`                      |
|  [05]   | Lifecycle rules with `expire`, `versions`, and the unfinished-upload rule                     | `expire`, `versions`          |
|  [06]   | One key per need with its bucket, a named bucket's key in every app that passes it            | `needs`                       |
|  [07]   | Each form's buckets, keys, and records with a move's copy passes and the apps' release        | `forms`, the diff             |

### [03.5]-[DERIVED_FACTS]

| [INDEX] | [FACT]                                                           | [OWNER]                         | [WRITTEN]                | [CHANGED_BY]                               |
| :-----: | :--------------------------------------------------------------- | :------------------------------ | :----------------------- | :----------------------------------------- |
|  [01]   | Bucket's name at its form                                        | Store's record                  | First apply of the share | A move to a form where that name is taken  |
|  [02]   | Key pair per need                                                | Secret store                    | First apply of the need  | Rotation, the need's removal, a move       |
|  [03]   | Public host label                                                | Derived each plan, never stored | None                     | A route of the bucket, a renamed request   |
|  [04]   | CORS rules                                                       | Bucket, read back each plan     | Each apply               | A route added, removed, or renamed         |
|  [05]   | Proxy routers for `s3.<zone>` and each public host | Each proxy's file provider      | Each apply               | A share added or removed, `public` changed |
|  [06]   | Move in progress and its pass                                    | Store's record                  | Apply after the merge    | Each pass, until the source retires        |

- B2 and R2 names are global or per account, so the engine names a bucket `<backend>-<environment>-<label>` and appends a suffix it records where that name is taken

### [03.6]-[MOVES]

A change of a bucket's form or instance is a move the plan shows, carried by `rclone` v1.76.0 (MIT) in a one-off container whose remotes the engine states as `RCLONE_CONFIG_*` variables, with no file:
1. Apply creates the target bucket with its options, key, and CORS, then copies every current object while apps write to the source
2. Next pass runs `rclone sync` to the target, then releases every app holding the bucket with the target's `ENDPOINT`, `REGION`, `BUCKET`, and key pair
3. Last pass copies with `--update` what reached the source before each app's release finished, keeping any later write at the target, then moves the public host to the target
4. Source stays retired with its data until `zirbana delete` names it

What a move keeps and loses:

| [INDEX] | [THING]                              | [AFTER_A_MOVE]                                                                    |
| :-----: | :----------------------------------- | :-------------------------------------------------------------------------------- |
|  [01]   | App rows, app code, record names     | Unchanged                                                                         |
|  [02]   | `PUBLIC_URL`                         | Unchanged, so URLs stored in rows stay valid                                      |
|  [03]   | `ENDPOINT`, `REGION`, `BUCKET`, keys | New values at the release of step 2                                               |
|  [04]   | Current objects                      | Copied                                                                            |
|  [05]   | Old versions                         | Copied oldest first under new ids and times; a stored version id does not survive |
|  [06]   | Expiry clocks                        | Restart, since a copy's `LastModified` is its upload                              |
|  [07]   | Presigned URLs made before step 2    | Fail once the source retires, within their own expiry of at most 7 days           |
|  [08]   | Deletes between steps 2 and 3        | Return in the target                                                              |
|  [09]   | Public address during step 3         | None until R2's custom domain certificate is active                               |
|  [10]   | CORS                                 | Derived again on the target                                                       |

- A `versions: true` bucket moves by `ListObjectVersions`, then `GetObject` and `PutObject` of each key's versions oldest first, since `rclone` copies current objects alone and the ledger's statements (`coverage.md` 01.4) cannot lose their history on a machine move
- The second round's trial found `--ignore-existing` dropping an overwrite made inside the window, and `--update` carrying it while keeping a later write at the target
- R2's custom domain replaces the public host's record, which R2 adds itself and removes with the domain (`r2/buckets/public-buckets/`), so step 3 deletes the engine's records first and serves no address until the domain's `status.ssl` reads `active`

### [03.7]-[SHARING]

Against `research/queue-model.md` section 05:

| [INDEX] | [SHARING]                                         | [BOUND]                                                                                                                     | [HOLDS]  |
| :-----: | :------------------------------------------------ | :-------------------------------------------------------------------------------------------------------------------------- | :------- |
|  [01]   | Every bucket of an environment on one SeaweedFS   | Disk: `s3.bucket.quota` needs a size no row states (`research/work-model.md` section 05.9)                                  | No       |
|  [02]   | SeaweedFS and PostgreSQL on one machine's disk    | `-volume.minFreeSpace` turns every volume read-only below its floor, 1% by default (`weed/command/server.go:73-74`, `:545`) | Yes      |
|  [03]   | Every bucket's memory, volumes, and restore point | None per bucket: one process, one `filer.backup`                                                                            | No       |
|  [04]   | Every public host and the S3 host on a proxy      | One proxy per machine, as every route already shares                                                                        | Accepted |
|  [05]   | Buckets at a vendor                               | Vendor capacity per bucket, a key per need                                                                                  | Yes      |

- Rows [01] and [03] bite: one app's uploads can fill the disk every bucket writes to, which observation's disk alert reports, and `instance(bucket, '<name>', { serves })` splits an app's buckets onto a server of its own
- Row [02] holds at 1% today, and the engine raises `-volume.minFreeSpace` to the machine's reserve so a full bucket stops SeaweedFS before PostgreSQL's WAL meets a full disk

### [03.8]-[COMPANIES]

| [INDEX] | [COMPANY]          | [NEEDS]                                                 | [SERVED_BY]                                           | [NOT_SERVED]                                 |
| :-----: | :----------------- | :------------------------------------------------------ | :---------------------------------------------------- | :------------------------------------------- |
|  [01]   | Marketplace        | Listing media, uploaded from the browser                | `public`, presigned `PUT` at `ENDPOINT`               | None                                         |
|  [02]   | Tenant SaaS        | Private attachments, EU residency                       | Presigned `GET`; a second environment's own S3 host   | Assets at each tenant's own domain           |
|  [03]   | AI product         | Objects under a vector store                            | Bare `bucket()`, server calls                         | None                                         |
|  [04]   | Ledger             | Statements and partner files kept unaltered             | `versions: true`                                      | Object lock for a retention a regulator sets |
|  [05]   | Device fleet       | Bulk sensor data, public firmware                       | `expire`, `public`                                    | None                                         |
|  [06]   | Media pipeline     | Upload, transcode, thumbnail apps on one bucket, a CDN  | Named bucket, `public` at R2 for video, by CDN terms  | Signed playback at a cached host             |
|  [07]   | Analytics product  | Raw events and replays                                  | `expire`                                              | None                                         |
|  [08]   | Mobile backend     | Uploads from phones, public media                       | Presigned `PUT`, `public`                             | None                                         |
|  [09]   | Shop               | Product images at its own name                          | `public`, a route of the bucket                       | None                                         |
|  [10]   | Developer platform | Large payloads from customers' servers, a widget's JSON | Presigned `PUT` needs no CORS; `*` on a public bucket | Browser uploads from customers' own origins  |

### [03.9]-[A_COMPANY_THAT_BREAKS_IT]

The central assumption is that every address a browser meets sits on a zone the backend states. A white-label product (`coverage.md` 01.2 at its enterprise tier) serves each tenant's assets at `assets.<tenant domain>`, a domain the tenant owns and adds at run time:
- Its public bucket serves at `<host>.<zone>` and nowhere else, and a tenant's domain is data its app writes, which no definition holds
- Its browser uploads from `app.<tenant domain>` fail CORS, since that origin is no route
- What serves it is a hostname per tenant at the zone's vendor (Cloudflare for SaaS custom hostnames) written by app code at run time, a category of its own outside this topic, and the bucket's form stays unchanged beneath it

## [04]-[MEMBERS_AND_VENDORS]

| [INDEX] | [CONCERN]       | [MEMBER_OR_VENDOR]     | [RELEASE]                          | [LICENSE]  | [MEASURED_HERE]                                                                               |
| :-----: | :-------------- | :--------------------- | :--------------------------------- | :--------- | :-------------------------------------------------------------------------------------------- |
|  [01]   | Object storage  | SeaweedFS              | 4.55, 2026-11-23                   | Apache-2.0 | 75 MiB working set, 156 MiB RSS with two buckets; 183 and 269 MiB after 600 objects of 100 kB |
|  [02]   | Object storage  | RustFS                 | 1.0.6; 1.0.7-preview.1, 2026-11-25 | Apache-2.0 | 17.7 MiB working set idle, no bucket                                                          |
|  [03]   | Proxy           | Traefik                | v3.8.0, 2026-11-23                 | MIT        | 19 MiB with both hosts                                                                        |
|  [04]   | Copy of a move  | rclone                 | v1.76.0, 2026-11-06                | MIT        | Not run                                                                                       |
|  [05]   | Hosted          | Cloudflare R2          | Provider v5.29.0, 2026-11-11       | Service    | None                                                                                          |
|  [06]   | Hosted          | Backblaze B2           | Provider v0.14.1, 2026-10-23       | Service    | None                                                                                          |
|  [07]   | Hosted, refused | Hetzner Object Storage | Service                            | Service    | None: no custom domain, and a host rewrite at Cloudflare needs its Enterprise plan            |

- `research/delivery.md` section 04 measured `weed server` at 368 to 547 MiB under its own load; SeaweedFS grows seven volumes per bucket on its first write (`/data` held `1` to `7` and `api-files_10` onward), so memory rises with buckets and objects
- RustFS's figure holds no bucket and no object, and is no comparison under load

Cost to the shop with no money:
- SeaweedFS on its one machine: $0, no sign-up, the memory of row [01], and the bucket's backup in the B2 bucket it already holds
- R2 in its place: $0 to 10 GB-month, 1 million writes, and 10 million reads a month, egress free (`r2/pricing/`, 2026-10-30), no memory on the machine, and one step a person takes, buying R2 in the dashboard before any token exists
- At fifty people under B2: $6.95 per TB-month past 10 GB free, operations free, egress free to Cloudflare and 3 times the stored data elsewhere, and two steps a person takes, enabling B2 and holding a payment history before its first public bucket

## [05]-[QUESTIONS]

| [INDEX] | [QUESTION]                                   | [ANSWER]                                                                                    |
| :-----: | :------------------------------------------- | :------------------------------------------------------------------------------------------ |
|  [01]   | What `public` gives under SeaweedFS          | `PUBLIC_URL` on the zone through the proxy, anonymous reads alone (trial rows [06] to [09]) |
|  [02]   | Whether R2 refuses `public` (decision [531]) | No: a custom domain on the zone serves it, by API and Terraform                             |
|  [03]   | Whether B2 holds `public`                    | Yes: `allPublic`, served at the zone through a proxied record and a rewrite rule            |
|  [04]   | Where a browser sends a presigned request    | `ENDPOINT`, one address for app and browser on every form                                   |
|  [05]   | Whether `cors` belongs in an app row         | No: origins are routes, and a literal origin differs by environment                         |
|  [06]   | What `expire` misses                         | Unfinished multipart uploads, now a derived 7-day rule in every bucket's rule list          |
|  [07]   | What `versions` does under R2                | Refused by name with the forms that hold it, closed by an environment row                   |
|  [08]   | How two apps share a bucket                  | A named bucket, as a named queue                                                            |
|  [09]   | What a move keeps                            | Section 03.6                                                                                |
|  [10]   | Whether a bucket meets the sharing rule      | Not for disk between buckets of one server; section 03.7                                    |
|  [11]   | Whether hosts sit two labels under the zone  | No: Universal SSL covers first-level names alone, so every host is one label under the zone |

Questions that stay open, each with what closes it:
- B2 serving `<PUBLIC_URL>/<key>` with native CORS rules through the rewrite rule under SSL mode Full (strict): one bucket of `allPublic` on a signed-in account
- Whether a Cloudflare Cache Rule on the free plan bypasses the cache for an object with no `Cache-Control`: `cache/how-to/cache-rules/settings/` read, then one rule on a real zone
- How long an R2 custom domain's certificate takes to read `active`: one `POST …/domains/custom`, `status.ssl` polled
- `HTTPRoute` `ReplacePrefixMatch` of `/` to `/<bucket>/` under Traefik's Gateway provider: one route in K3s v1.37.2
- `-volume.minFreeSpace`'s reserve: a fill of a small disk holding SeaweedFS and PostgreSQL, PostgreSQL's writes read after SeaweedFS turns read-only

## [06]-[DRAFTED_ROWS]

Rows in the form of `DESIGN.md` section 16:

> | [new-1] | `public: true` of a bucket serves an anonymous `GET` and `HEAD` of each object at `<PUBLIC_URL>/<key>`, a listing and every write staying signed, and the bucket's record holds `PUBLIC_URL`: `https://<host>.<zone>`, the host a named bucket's name or `<app>-<key>` in kebab case, an environment's `label` adding `-<label>` as to every derived host, replaced by a `route(<bucket>, { subdomain })`, and a host equal to a route's or a derived host's refused by name; under SeaweedFS a policy of `Principal: *` and `s3:GetObject` with a proxy router that matches `GET`, `HEAD`, and `OPTIONS` and adds the prefix `/<bucket>`, under R2 a `cloudflare_r2_custom_domain` on that host, under B2 `bucket_type = "allPublic"` behind a record proxied whatever the route form and a rewrite rule to `/file/<bucket>`, and under `local` `http://127.0.0.1:<port>/<bucket>`; each public host behind Cloudflare takes a Cache Rule following the object's `Cache-Control` and bypassing the cache where none is set; a public bucket in an environment with no zone, or under R2 or B2 with a zone not at Cloudflare, is refused by name; replaces decision [465] and the `public` half of [531] | Anonymous reads through the prefixed router answered 200 and a listing and writes 403 or 404 (trial, 2026-11-25), R2 serves public reads by custom domain alone and keeps listing private (`r2/buckets/public-buckets/`, 2026-11-12), B2 serves no custom host and its guide fronts it with a proxied CNAME and a rewrite (2026-06-26), Universal SSL covers first-level names alone, and an address on the backend's own zone survives a move, so a URL a row stored stays valid |

> | [new-2] | A bucket's `ENDPOINT` is the one address its app and a browser both reach: in an environment with a zone, `https://s3.<zone>` (`s3-<label>` under a `label`), a DNS-only record with a publicly trusted DNS-01 certificate under every route form, whose proxy routes each bucket share's path prefix alone to the instance's S3 port, each machine's CoreDNS, and K3s's through `coredns-custom` under a cluster, answering the name with a proxy's private address, and a Tunnel route where the machine has no public address; under R2 and B2 the vendor's S3 endpoint; under `local` the loopback port; with no zone the private address of decision [334]; amends decisions [334] and [465] | A presign for a private host failed at the public one with `SignatureDoesNotMatch`, while signed calls, presigned `PUT`, `GET`, and a three-part multipart upload, and preflights through the proxy answered 200 and `/` answered 404 (trial and second round, 2026-11-25); SeaweedFS 4.55 verifies against forwarded hosts (`weed/s3api/auth_signature_v4.go:1047-1130`); R2 presigns on its S3 endpoint alone (`r2/api/s3/presigned-urls/`, 2026-11-12) |

> | [new-3] | A bucket takes no `cors`: each bucket allows `GET`, `HEAD`, `PUT`, and `POST` from every route origin of its environment, with every request header, `ETag` exposed, and a max age of 3600 seconds, a public bucket adds `GET` and `HEAD` from `*`, each apply that changes a route rewrites the rules and purges a cached public host, each copy of an `each` environment takes buckets of its own listing its own origins and removed with it, `plan` refuses a bucket past B2's 100 per account, and under `local` no rule is written, so SeaweedFS's server-wide `*` serves; under B2 the rules are native and name the S3 operations and `b2_download_file_by_name`; replaces decision [466] | Origins a browser sends from are the environment's routes, which an app row that lists them repeats and which differ per environment; SeaweedFS falls back to its server-wide list only for a bucket with no rules (`weed/s3api/cors/middleware.go:42-67`), R2 applies bucket rules on custom domains (`r2/buckets/cors/`, 2026-09-23), and B2's S3-set rules cover S3 operations alone (`docs/cloud-storage-cross-origin-resource-sharing-rules`, 2025-07-17) |

> | [new-4] | Every bucket's rule list expires an unfinished multipart upload 7 days after it starts, written beside any `expire` rule, and `expire` stays one value per request, a second lifetime being a second request; amends decision [467] | R2 sets that rule on each new bucket and `cloudflare_r2_bucket_lifecycle` replaces the whole list (`internal/services/r2_bucket_lifecycle/schema.go:47` at `v5.29.0`), B2's `days_from_starting_to_canceling_unfinished_large_files` holds it with no default, and an upload a browser abandons is stored and billed until a rule removes it |

> | [new-5] | Self-hosted members take a bucket's options through S3 calls of decision [464], and hosted forms through their Terraform resources: R2 `cloudflare_r2_bucket_cors`, `cloudflare_r2_bucket_lifecycle`, and `cloudflare_r2_custom_domain`; B2 `bucket_type`, native `cors_rules`, and `lifecycle_rules` of `b2_bucket`, `expire: N` as `days_from_uploading_to_hiding = N` with `days_from_hiding_to_deleting` of 1, or of N under `versions: true`, and `versions: false` as `days_from_hiding_to_deleting = 1`; `versions: true` under R2 alone is refused as `Unhonored` by that form, naming `backblaze.b2` and the self-hosted members; amends decisions [464] and [531] and replaces open-rows-8 [new-4] | `BRIEF.md` decision [18] runs vendor resources through OpenTofu, the providers at `v5.29.0` and `v0.14.1` type each option, `days_from_hiding_to_deleting` governs every noncurrent version (`b2/templates.go:342-346`), and R2 implements no `PutBucketVersioning` (`r2/api/s3/api/`, 2026-11-10) |

> | [new-6] | `bucket(name, {...})` names a bucket the backend owns, which every app passing that value reads and writes, as a named queue is shared; each need of a bucket takes a key of its own: an IAM user per need under SeaweedFS, a token scoped to its bucket under R2, a `b2_application_key` with `bucket_ids` under B2; amends decisions [281], [188], and [525] | Upload, transcode, and thumbnail apps of `coverage.md` 01.6 write and read one bucket, which an unnamed request private to its app cannot serve, `positional: ["name"]` is the queue's builder form already, and B2 keys take a `bucketIds` list (`apidocs/b2-create-key`, 2026-09-11) |

> | [new-7] | A bucket whose form or instance changes moves in a one-off container: under `versions: false` by `rclone`, a copy while apps write, `rclone sync`, the release of each app holding it with the target's values, a copy with `--update`, then the public host moved once its certificate is active; under `versions: true` by `ListObjectVersions` and each key's versions copied oldest first; the source retires with its data until `zirbana delete`, and the plan states that version ids and expiry clocks do not carry; amends `research/growth.md` [new-14] and `research/shape-whole.md` [new-5] | Every S3 form serves a listing and a copy, `--ignore-existing` dropped an overwrite inside the window where `--update` carried it (second round's trial, 2026-11-25), `rclone` copies current objects alone, `PUBLIC_URL` stays on the zone, and an object's `LastModified` is its upload at the target |

> | [new-8] | SeaweedFS runs with `-volume.minFreeSpace` raised from its 1% to the machine's reserve, and every bucket of one instance shares its disk, memory, and restore point with no bound per bucket, the plan naming each sharing request, and `instance(bucket, '<name>', { serves })` splitting them; amends decision [265] | `-volume.minFreeSpace` turns every volume read-only on low disk (`weed/command/server.go:73-74`, `:545`), and a bucket quota needs a size no row states (`research/work-model.md` section 05.9) |

## [07]-[CHANGES]

Lines of `SHAPE.md` at `BASE`:
- 176: `files: bucket({ public: true, expire: '30d', versions: true })`, the `cors` value gone
- 221: `bucket` takes a name, `public`, `expire`, and `versions`
- 222: `public: true` reads each object at `PUBLIC_URL` with its key appended
- 223: `cors` leaves the sentence, and a new line states origins as the environment's routes
- 224: `versions` alone is refused under R2, by name with the forms that hold it
- 337: a route's target is a process, a container, or a public bucket
- 443: `bucket` requests give `ENDPOINT`, `REGION`, `BUCKET`, `ACCESS_KEY_ID`, `SECRET_ACCESS_KEY`, and `PUBLIC_URL` where public
- 669: "no field needs a reserved word" fails for `public`, a C# keyword its builder's named argument spells `@public`, as `research/shape-whole.md` section 02.5 already spells `from` as Python's `from_`; the line takes the generator's escape of each keyword

Lines of `research/shape-whole.md` at `HEAD`:
- 02.1's reason for `cloudflare.r2()`, "browser uploads need a public host", leaves, since row [new-2] gives SeaweedFS that host; R2 on day one rests on SeaweedFS's memory and R2's free tier alone

Landed code and tests:
- `crates/document/src/app.rs:129-132`: `cors` and its `Origin` import leave `Objects`; `name: Option<Name>` joins it, and the builder's `positional` becomes `["name"]`
- `crates/types/src/identity.rs:54-73`, `crates/types/src/lib.rs:12`, `crates/types/src/refusal.rs:228`: `Origin`, its validator, and `Rule::Origin` leave
- `tests/src/apps.rs:90`, `:300`, `:304`, `:316-340`: cases of `cors` and `Origin` leave; cases of a named bucket and of two apps passing it join
- `tests/fixtures/portfolio/backend.ts:12`, `backend.py:15`, `document.json:11`: `cors` leaves
- `packages/javascript/zirbana/src/generated/zirbana.ts` and `packages/python/zirbana/python/zirbana/_generated/__init__.py`: regenerated
- Open-rows-8 [new-2] and [new-3] keep `holds` and `Field`, with `Field::Cors` gone and `Public` held by every form

## [08]-[PHASE]

| [INDEX] | [PHASE] | [SLICE]                                                                             | [WAITS_ON]                               |
| :-----: | :------ | :---------------------------------------------------------------------------------- | :--------------------------------------- |
|  [01]   | [06]    | S8: named bucket, no `cors`, the unfinished-upload rule, `PUBLIC_URL` under `local` | Rows [new-1], [new-3], [new-4], [new-6]  |
|  [02]   | [06]    | S10: `PUBLIC_URL` in each language's record where public                            | Slice [01]                               |
|  [03]   | [07]    | S12: the S3 host and public hosts on every proxy, CoreDNS lines, derived CORS       | S12's routes, S19's CoreDNS, row [new-2] |
|  [04]   | [07]    | S11: `-volume.minFreeSpace`                                                         | The fill trial of section 05             |
|  [05]   | [07]    | S20: a bucket's move between instances, versions included                           | S20, slice [03]                          |
|  [06]   | [08]    | S11 of `research/delivery.md`: a preview copy's own buckets                         | Slice [03]                               |
|  [07]   | [10]    | R2 and B2 bucket forms through their Terraform resources, the public host per form  | The B2 and cache trials of section 05    |
|  [08]   | [11]    | `HTTPRoute`s, `coredns-custom`, and the lifecycle `CronJob`                         | Phase [11]'s Gateway, the rewrite trial  |

- Open rows [191] and [192] of `STANDARD.md` section 08 narrow to `versions` and `replicas`, and row [169] keeps its presign trial for SeaweedFS's calls alone, since hosted forms leave S3 option calls

## [09]-[SECOND_ROUND]

One fresh reader, given this file and the purpose alone, attacked it with runs of its own on SeaweedFS 4.55 behind Traefik v3.8.0 and `rclone` v1.76.0, and returned `fix`: one endpoint, an address on the zone, no `cors`, and named buckets stood against its strongest alternatives. What it changed:
- Overturned: hosts two labels under the zone, since Universal SSL covers first-level names alone and `research/shape-whole.md` at `HEAD` puts every host one label under, with `label` as its prefix
- Corrected: B2's `days_from_hiding_to_deleting` of 1 under `expire` deleted old versions of a `versions: true` bucket after a day; R2's default abort rule is replaced by any rule list the engine writes; `--ignore-existing` dropped an overwrite where `--update` carries it; `-volume.minFreeSpace` already defaults to 1%; decision [18] is `BRIEF.md`'s
- Added: a versioned move copying each version, a Cache Rule following `Cache-Control`, a preview copy's own buckets, B2's 100-bucket refusal, K3s's `coredns-custom`, the Tunnel's 100 MB body, a publicly trusted certificate for the S3 host under `cloudflare.proxy()`, B2's record proxied under every route form, and the reason `research/shape-whole.md` gave for R2 on day one leaving
- Settled by its runs: a presigned multipart upload through the S3 host, keys with spaces, `+`, non-ASCII, and an encoded slash through the public prefix, and a foreign preflight at a public bucket answering 200 with no `Allow-Methods`
- Refused: none

## [10]-[UNVERIFIED]

- Unverified: whether R2's dashboard purchase is the only person's step before a token, which a new account's first `wrangler r2 bucket create` settles
- Unverified: whether a token scoped to one R2 bucket can be made by API with no dashboard, which `POST /accounts/{id}/tokens` with an R2 bucket resource settles
