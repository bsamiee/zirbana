# [OBJECT_STORAGE]

Object storage category: its members, the one object contract every form holds, SeaweedFS's server, bucket shares, the S3 client, options, vendor buckets and keys, the engine's S3 front, backup, restore, and upgrade.

Object storage holds an app's buckets on SeaweedFS by default, RustFS its other member, and on Cloudflare R2, AWS S3, Cloud Storage, or Azure Blob Storage as its hosted forms.

## [01]-[MEMBERS]

Object storage shows why the entry rule exists, and each product stands by what it does:

| [INDEX] | [PRODUCT] | [STANDING] | [LICENSE]  | [REASON]                                                                                          |
| :-----: | :-------- | :--------- | :--------- | :------------------------------------------------------------------------------------------------ |
|  [01]   | SeaweedFS | Default    | Apache-2.0 | One binary serving S3, POSIX files, and S3 Tables, with a lifecycle pass, IAM, and an SSE key     |
|  [02]   | RustFS    | Member     | Apache-2.0 | Answers as SeaweedFS does at 1.0.7, and fetches an update check by default                        |
|  [03]   | Garage    | No member  | AGPL-3.0   | Release v2.6.0 overwrote an object under `If-None-Match: *`, refused bucket policy and versioning |
|  [04]   | MinIO     | No member  | AGPL-3.0   | Repository archived, and its README states it is no longer maintained                             |

- RustFS serves on port 9000 and takes every call of the engine under the same signing as SeaweedFS
- RustFS fetches `version.rustfs.com/latest.json` unless `RUSTFS_CHECK_UPDATE=false`, which its container sets
- RustFS serves SSE-S3 only with `RUSTFS_SSE_S3_MASTER_KEY` set, which the engine sets to a generated key the unit keeps
- Both members run their official images by digest, configured by command arguments, variables, and files on their volumes alone

## [02]-[CONTRACT]

Every form holds one object contract, so a move of form changes no app code:
- Objects are read and written through the S3 API at `ENDPOINT`, by `PUT`, `GET`, `HEAD`, a plain `DELETE`, and a listing
- Browsers upload by one presigned `PUT`, or for a larger file by presigned `UploadPart` `PUT`s
- Servers open and complete those uploads by `CreateMultipartUpload` and `CompleteMultipartUpload`
- R2 presigns no `POST`, so no browser `POST` enters the contract
- Conditional writes take `If-None-Match` and `If-Match` on `PutObject`, which R2 evaluates atomically against the committed bucket
- Contract holds no object tagging and no version id: R2 implements no `PutObjectTagging`, `GetObjectTagging`, or `x-amz-tagging`
- S3 assigns a version id at each write and no copy sets one, so an app holding one would break at its bucket's first move
- R2 takes one concurrent write per second to one key, which the plan states beside each R2 bucket

Hosted forms and how each holds the contract:

| [INDEX] | [FORM]             | [ENDPOINT]                      | [CONDITIONAL_WRITES]                              |
| :-----: | :----------------- | :------------------------------ | :------------------------------------------------ |
|  [01]   | `cloudflare.r2()`  | R2's S3 endpoint of its account | Its own                                           |
|  [02]   | `aws.s3()`         | S3's regional endpoint          | Its own, `If-None-Match` and `If-Match` on writes |
|  [03]   | `google.storage()` | Engine's S3 front               | Front's, as `x-goog-if-generation-match`          |
|  [04]   | `azure.blob()`     | Engine's S3 front               | Front's, as Blob's `If-None-Match` and `If-Match` |

- Cloud Storage's XML API takes `If-None-Match` on a read alone and conditions a write on `x-goog-if-generation-match`, so app code reaches it through the front
- Azure Blob Storage speaks no S3 API, and Microsoft.Storage serves Blob REST alone, so app code reaches it through the front
- S3 serves no HTTPS host of a zone's name, so its `public` takes a CloudFront distribution on the zone
- Backblaze B2 answers 501 `NotImplemented` to every conditional write, so it holds a `backup` bucket alone

## [03]-[SEAWEEDFS]

SeaweedFS 4.55 runs its image's `server` command with these flags:

| [INDEX] | [FLAG]                              | [REASON]                                                                                      |
| :-----: | :---------------------------------- | :-------------------------------------------------------------------------------------------- |
|  [01]   | `server -s3`                        | Single production node, where `weed mini` presets an admin page, WebDAV, and development keys |
|  [02]   | `-ip=127.0.0.1`, `-ip.bind=0.0.0.0` | Advertises loopback and binds every address of its container                                  |
|  [03]   | `-s3.port=8333`                     | Port the environment's reverse proxy reaches, and the container publishes none                |
|  [04]   | `-volume.preStopSeconds=1`          | 10 s made a stop take 12 s, which Docker's 10 s ended by `SIGKILL`, and 1 s exits 0           |
|  [05]   | `-master.telemetry=false`           | No request leaves for SeaweedFS's telemetry                                                   |
|  [06]   | `-s3.autoCreateBucket=false`        | Buckets exist only where a share creates them                                                 |
|  [07]   | `-s3.iam.readOnly=false`            | S3 port takes IAM writes only under it                                                        |
|  [08]   | `-metricsPort=9327`                 | Machine's Collector scrapes it, and it publishes no host port                                 |

- `-s3.allowedOrigins` keeps its default `*`, since each bucket answers a preflight by its own CORS rule and the server's serves the rest
- Under any other list SeaweedFS 4.55 hands 403 on as an error code at a preflight to `/` or a health path from an origin outside it
- That preflight ends its connection with no answer and logs a panic stack, which an empty list showed on each request while `*` answered 200
- Entrypoint of the image prefixes `weed` to a first word it has no case for
- Its `server` case adds `-dir=/data`, `-master.volumeSizeLimitMB=1024`, and `-volume.max=0` where the command holds none, so it names none
- `weed server -s3` serves an Iceberg REST catalog on 8181 by default, which the image exposes no port for and no route reaches
- Each bucket is a collection of its own, and SeaweedFS 4.55 grows 7 volumes for a collection at its first write
- Under `-volume.max=0` a disk holds as many volumes as its unclaimed space over 1024 MiB, each volume claiming its unused room
- Under 8 slots a third bucket's first write answered 500 `No writable volumes and no free volumes left`, since the first buckets held 7 volumes and 1
- Engine sets `WEED_MASTER_VOLUME_GROWTH_COPY_1` to the instance's count of volume servers, 1 on a machine, so an empty bucket refuses no other bucket's write
- Instance joins a Docker network of its own beside its environment's reverse proxy, so no app reaches its filer, master, volume, or Iceberg port
- Readiness is `{ http: ':8333/healthz' }`, probed by the engine's probe helper
- Callers reach the S3 port through the proxy, its handler answers 503 while draining, and the filer's `:8888/healthz` says nothing of that port
- Engine sets `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` of the container to a generated admin key
- With no identity every request passes, and both variables make an admin identity from the first start with no `-s3.config` file to write
- Engine sets `WEED_S3_SSE_KEK` to a generated key-encryption key of 64 hex digits, which the unit keeps beside the admin key
- With no key an SSE-S3 write answers `500 InternalError`, and the variable turns SSE-S3 on
- SeaweedFS 4.55 decodes `WEED_S3_SSE_KEK` as 64 hex digits and refuses other text
- `WEED_S3_SSE_KEY` takes any text through HKDF, is refused beside `WEED_S3_SSE_KEK`, and is refused once its filer holds a key
- SeaweedFS verifies a signature against each host its request's `X-Forwarded-Host`, `X-Forwarded-Port`, and `Host` allow, so a presign for the proxy's host passes there

Under `'cluster'`:
- SeaweedFS runs as a StatefulSet, a pod per copy, its copies made by SeaweedFS's own replication as below
- Each host it serves is an `HTTPRoute` of the environment's Gateway, and a public host's prefix a `URLRewrite` filter of `ReplacePrefixMatch`
- Its lifecycle pass is a `CronJob` running `weed shell` with `-master` at the master's Service and `-s3` at the S3 gRPC port of that Service, which the command requires
- Its cursors stay under the filer's `/etc/s3/lifecycle/daily-cursors/`, so a pass a pod loses resumes

Copies:
- `replicas` of a `place` row placing a SeaweedFS instance counts its servers, one by default, each on a machine or pod of its own
- Each server runs its master, volume server, filer, and S3 port, and its volume server names its machine as its `-rack`
- Instances of more than one server write each volume by `-defaultReplication=0<n-1>0`, a copy on every server's rack, so each object sits on every server
- Its digits count copies in other data centers, other racks, and other servers of one rack, each 0 to 9, so an instance holds at most 10 copies
- Masters form one Raft group by `-peers`, and an instance of 2 servers runs a third master alone on another machine, so a lost server keeps the quorum
- Filers keep their metadata in a database `<instance>_filer` of the environment's PostgreSQL instance by the `postgres2` store, so every filer reads one namespace
- One server's filer holds a local `leveldb2` store, so an instance of one server needs no PostgreSQL
- Writes answer once every copy of their volume holds them, SeaweedFS's own rule for a replicated volume
- `<instance>.part.internal` answers every server, each serving the S3 API over the shared namespace, so no failover exists
- New servers take copies by `volume.fix.replication` from the others, and a server serves once `volume.check.disk` finds none missing
- Lowered counts move each volume off a leaving server by `volume.balance` before it stops, its volume kept until `zirbana delete`
- RustFS copies by its multi-node mode, `RUSTFS_VOLUMES` naming every server's folder, objects erasure-coded across them
- That mode takes 4 servers or more, so a RustFS instance of 2 or 3 copies is refused at planning, naming RustFS's bound

## [04]-[SHARES]

Each bucket share `b`, its spelling, is made on the S3 port by `CreateBucket` of `b`, then IAM `CreateUser` of `b`, `CreateAccessKey`, and `PutUserPolicy` named `b`. `aws-sdk-iam`'s `CreateAccessKey` takes a user name alone, so SeaweedFS generates the key, and the `Create` that returns it seals it into the record. The policy allows `s3:GetObject`, `s3:PutObject`, `s3:DeleteObject`, and `s3:ListBucket` on `arn:aws:s3:::b` and `arn:aws:s3:::b/*` alone.

- Shares of a bucket under `lock` allow `s3:GetObject`, `s3:PutObject`, and `s3:ListBucket` alone
- Apps read, write, list, and delete their objects and delete no bucket, which `Admin:<bucket>` allows
- No grant names tagging, since the contract holds none, and SeaweedFS under `local` refuses what R2 refuses
- No SDK sends `WriteAcp` unasked, so the policy grants none
- Keys made so write and list their own bucket alone and are refused every IAM write
- Spellings ending `-s3alias` are refused at planning by name: SeaweedFS 4.55 refuses such a bucket, and app `x` with key `s3alias` spells one
- Share procedure observes by an admin-signed `HeadBucket`, IAM `GetUser`, `ListAccessKeys` with each key's `Status`, and `GetUserPolicy`

Observed state maps to operations:
- Bucket absent -> `CreateBucket`
- User absent -> `CreateUser`, `CreateAccessKey`, and `PutUserPolicy`
- Record's key absent from the user -> `CreateAccessKey`, its answer sealed, and a lost answer's unrecorded key set `Inactive` before a new one
- Record's key `Inactive` -> `UpdateAccessKey` with `Status=Active`
- Policy that differs from the stated one -> `PutUserPolicy`
- Another active key of the user -> `UpdateAccessKey` with `Status=Inactive`
- Share no request wants -> `UpdateAccessKey` with `Status=Inactive` for each active key

Retiring sets a key's status and never the user's:
- Each `UpdateAccessKey` operation states the status it sets, and one value reads `ListAccessKeys`' `Status` and writes it
- SeaweedFS 4.55's IAM API on the S3 port serves `SetUserStatus`, `UpdateAccessKey`, `GetUser`, and `ListAccessKeys`
- `GetUser` returns the name alone, and `ListAccessKeys` reports each key's `Status` and never the `Disabled` that `SetUserStatus` sets
- Users retired by `SetUserStatus` read as active, and one asked for again is never enabled
- `UpdateAccessKey` sets what `ListAccessKeys` reads, and authentication refuses that key
- Uploads by an `Inactive` key answer 403, and its bucket's objects stay
- `weed shell` serves the lifecycle pass alone

Every bucket of one instance shares its disk, memory, and restore point, and every bucket of one vendor account its caps and API limits, with no bound per bucket. The plan names each sharing request and each account as one failure domain, and `instance(bucket, '<name>', { serves })` splits an instance's buckets onto a server of its own.

## [05]-[CLIENT]

Every object and bucket call of the engine runs through `aws-sdk-s3`, one client per endpoint, and SeaweedFS's IAM API through `aws-sdk-iam` at its S3 port:
- Each client takes its endpoint, its region, and the admin key or the key a call needs, from the unit's record
- Self-hosted members take path-style addressing, since SeaweedFS answers `<bucket>.<host>` with an empty listing or `NoSuchBucket`
- Region is `us-east-1` on a self-hosted member, which ignores it, and `auto` on R2
- `request_checksum_calculation` and `response_checksum_validation` are `WhenRequired`, so no S3-compatible store meets a checksum it lacks
- Each call is signed in its `Authorization` header over its payload's hash, so a body reaching the server is the body signed and no presigned admin URL exists
- IAM calls are `aws-sdk-iam`'s query-protocol `POST /` at the S3 port, which SeaweedFS reads its parameters from
- Presigned URLs an app serves to a browser come from its own S3 client, and the engine presigns none
- Conditional writes, `ETag` reads, and `If-Match` copies are typed fields of `aws-sdk-s3`'s builders, which the transfer and the state manifest use
- R2's bucket-level calls go through Cloudflare's generated client, since R2's lock rules and custom domains have no S3 call
- R2 answered 400 to a presigned `CreateBucket` and to presigned reads of versioning, CORS, and lifecycle, and B2 501 to a presigned `CreateBucket`

## [06]-[OPTIONS]

`bucket(...)` takes these options, which the engine sets with its admin key, reads back by each plan, and sets again where they differ:

| [INDEX] | [OPTION] | [DEFAULT] | [SELF_HOSTED]                                  | [R2]                                             |
| :-----: | :------- | :-------- | :--------------------------------------------- | :----------------------------------------------- |
|  [01]   | `public` | `false`   | `PutBucketPolicy`                              | `r2-add-custom-domain` on the zone               |
|  [02]   | `expire` | Never     | Lifecycle `Expiration`                         | `r2-put-bucket-lifecycle-configuration` of `Age` |
|  [03]   | `lock`   | `false`   | Proxy sets `If-None-Match: *`, no delete grant | `r2-put-bucket-lock-configuration`               |

- Share's own key is refused every call of the table, so an app's key changes no option
- Every form holds every option, so no bucket option is refused as `Unhonored` by a form
- `public: true` serves an anonymous `GET` and `HEAD` of each object at `<PUBLIC_URL>/<key>`, a listing and every write staying signed
- `public` is a bucket policy of `Principal: *` and `s3:GetObject` on `arn:aws:s3:::<bucket>/*` on a self-hosted member
- Under such a policy SeaweedFS serves an anonymous `GET` and refuses an anonymous `PUT` and listing
- `public` under R2 is a custom domain on the environment's zone, which sits in the R2 account, and never `r2.dev`, which Cloudflare rate-limits
- One `r2-add-custom-domain` call attaches that domain with the bearer token alone, and R2 writes the zone's record at the attach and removes it at `r2-delete-custom-domain`
- `r2-get-custom-domain-settings` reads each domain back, its status `Initializing` until active
- `PUBLIC_URL`'s host is one label under the zone on R2, since Universal SSL covers first-level names alone
- R2 issues each custom domain its own certificate, and serves one bucket at more than one custom domain
- Every bucket holds one CORS rule: `GET`, `HEAD`, `PUT`, and `DELETE` from `*`, every request header, `ETag` exposed, a max age of 3600 seconds
- Rule's methods are those R2 presigns, and `*` refuses nothing a presigned URL allows, since its signature is its whole authority
- R2 takes that rule by `r2-put-bucket-cors-policy`, and a self-hosted member by `PutBucketCors`
- Origins a customer adds at run time sit in no definition, so a list derived from routes would refuse them where `*` serves them
- Every bucket's lifecycle list aborts an unfinished multipart upload 7 days after it starts, R2's own default, which a written list replaces
- `expire` is a time in whole days, and a time of no whole days is refused at its path as `Value`
- `lock: true` lets no app key delete, hide, or replace what a key shows, from its first write until `expire` removes it, on every form
- R2 holds `lock` by a lock rule of prefix `""` and condition `Age` of `expire`'s days, or `Indefinite` with no `expire`
- R2's rule refuses an overwrite, a delete, and a multipart completion over a present key with 409
- R2's lock rules take precedence over its lifecycle rules
- Self-hosted members hold `lock` through the environment's reverse proxy, which sets `If-None-Match: *` on every `PUT` and `POST` but one to an unlocked bucket's path, `/<bucket>` or under `/<bucket>/`
- SeaweedFS and RustFS answer such a write over a present key with 412 and take one of racing writes to a new key
- SeaweedFS reads no `s3:if-none-match` condition, and RustFS reads it only where a client sends the header, so neither server requires the header itself
- Shares of a locked bucket hold no delete, so an app's delete answers 403 and its rename is refused
- Self-hosted instances publish no host port, and their environment's reverse proxy is every caller's one route to their S3 port, admin calls included
- Locked buckets stay unversioned, and adding or removing `lock` changes the proxy's rule and the share's policy in place
- Under `'cluster'` an `HTTPRoute` filter `RequestHeaderModifier` sets the header, and a `NetworkPolicy` allows the instance's ports from the Gateway alone

`weed server -s3` stores lifecycle rules and applies none, since the admin server's scheduled job or a pass by hand alone applies them. The engine runs `s3.lifecycle.run-shard -shards 0-15 -s3 localhost:18333 -events 0` through `weed shell` in an exec in the member's container, one call over every bucket, at each start of `up` and every 24 hours while `up` runs, and on a machine a supervisor timer runs it. The command refuses a call with no shard or no `-s3`, and loads every bucket's rules in one pass over 16 shards.

- Piped `weed shell` exits 1 where the command returns an error: no `-s3`, a delete that cannot reach the S3 gRPC port, or a walker's halted outcome
- It exits 0 on a replay pass halted by `RETRY_LATER` or `BLOCKED`, on deletes an object lock skips, and on malformed rules, printed as `warning:` lines
- Such a pass prints `shards 0-15 complete; cursors checkpointed` as a full one does, so its exit status shows no halted pass and no skipped delete

## [07]-[VENDOR_BUCKETS]

Names:
- Buckets the engine names at a vendor, for a share under `forms`, are `<backend>-<environment>-<share spelling>-<hash>`
- `<hash>` is 8 hex digits of the SHA-256 over the vendor account id, the backend, the environment, and the share spelling
- Name part before the hash is cut so the whole name holds 63 characters at most
- Buckets a writer names are held as written, for the vendor to refuse
- B2's names are global across every account and 6 to 63 characters, and R2's are unique per account and 3 to 63
- Both take lowercase letters, digits, and hyphens, with no hyphen at either end
- B2 refuses a bucket name starting `b2-`, reserved for Backblaze, and B2 holds a backend's `backup` buckets
- Check refuses a backend named `b2` or starting `b2-` where B2 holds any of its buckets, naming Backblaze's reserved prefix

R2 buckets:
- `r2-create-bucket` makes each bucket under its jurisdiction, and `name`, `locationHint`, and jurisdiction are create-only, so a change of one is a move
- R2 buckets with a jurisdiction answer at `https://<account>.<jurisdiction>.r2.cloudflarestorage.com` alone, which its `ENDPOINT` names
- R2 buckets hold no tag, so a bucket's derived name is its ownership claim, which R2 enforces unique in its account and jurisdiction
- Plans read each bucket by `r2-get-bucket` of its derived name, the one recovery a lost create answer takes

S3 buckets:
- Each bucket is a Cloud Control `AWS::S3::Bucket` under its derived name, its tags its ownership mark, recovered by `GetResourceRequestStatus`
- Each share is an IAM user with an inline policy on its bucket alone and an access key, as on SeaweedFS
- `expire` is a lifecycle rule of `Expiration` in days, and every bucket's rule aborts an unfinished multipart upload after 7 days
- `lock` is a bucket policy denying `s3:PutObject` without `s3:if-none-match` and every `s3:DeleteObject`, which S3 enforces on each write
- Buckets stay unversioned under `lock`, since the contract holds no version id
- `public` is a CloudFront distribution reading the bucket through an origin access control, its certificate and record on the zone

Cloud Storage buckets:
- Each bucket is made by `google-cloud-storage`'s `StorageControl`, its labels its ownership mark, read back by `get_bucket` of its derived name
- Each share is a service account holding `roles/storage.objectCreator` and `roles/storage.objectViewer` on its bucket alone, with an HMAC key
- `expire` is a lifecycle rule of `Delete` at `age`, and `lock` a retention policy of `expire`'s days, or of the longest Cloud Storage holds with no `expire`
- Neither role holds `storage.objects.delete`, so a share neither deletes nor overwrites, which Cloud Storage refuses without it

Azure Blob containers:
- Each instance is a storage account of its derived name, its tags its ownership mark, and each bucket a container of it with its `metadata`
- `expire` is a management policy deleting a blob a stated count of days after its creation
- `lock` is a time-based immutability policy of `expire`'s days on its container, or a legal hold with no `expire`, which refuses an overwrite and a delete
- Shares hold keys of the front, which the front alone checks, and the front reaches the account by its account key

S3 front, the engine's own:
- Program `gateway` serves the S3 API for `google.storage()` and `azure.blob()` buckets, on every machine of its environment as it serves keys and models
- Each machine's reverse proxy routes the bucket's host and `ENDPOINT` to its own machine's front, so a browser's presigned URL reaches it
- Front checks each request's signature against the share's key in the unit's record, its policy as SeaweedFS's, and refuses every other key
- Front signs its own call to Cloud Storage's XML API by the share's HMAC key, and to Blob REST by its account key
- `If-None-Match: *` on a write maps to `x-goog-if-generation-match: 0` at Cloud Storage and to `If-None-Match: *` at Blob
- `If-Match` on a write maps to the generation, or the Blob `ETag`, the front reads under the object's own precondition, so racing writes stay atomic at the store
- Each object keeps its S3 `ETag` in its metadata where the store's own differs (Blob's), and the front answers that `ETag`, so a move keeps it
- Multipart uploads map to Cloud Storage's XML multipart upload and to Blob's `Put Block` and `Put Block List`
- Public objects take the front at their bucket's host, which reads each object with its own credential and serves an anonymous `GET` and `HEAD`
- Every request of the front is an OTLP span and metric of its bucket, and one machine's front failing fails that machine's calls alone

s3proxy serves the S3 API over Cloud Storage and Azure Blob in Java, and its mapping of conditional writes and multipart uploads is taken here.

Keys per form:

| [INDEX] | [FORM]        | [KEY]                                  | [SECRET_RETURN]                           | [FENCE]                        |
| :-----: | :------------ | :------------------------------------- | :---------------------------------------- | :----------------------------- |
|  [01]   | SeaweedFS     | IAM user per share, its access key     | Key at create alone                       | Read and list policy           |
|  [02]   | RustFS        | IAM user per share, its access key     | Key the engine draws and sets             | Read and list policy           |
|  [03]   | R2            | Account token scoped to its bucket     | `value` at create, its SHA-256 the secret | `policies` of Object Read      |
|  [04]   | B2            | Key naming its bucket in `bucketIds`   | `applicationKey` at create alone          | Key deleted, so reads stop too |
|  [05]   | AWS S3        | IAM user per share, its access key     | `SecretAccessKey` at create alone         | Read and list policy           |
|  [06]   | Cloud Storage | Service account and HMAC key per share | `secret` at create alone                  | Viewer role alone              |
|  [07]   | Azure Blob    | Front's key per share                  | Key the engine draws for the front        | Front refuses its writes       |

- R2's S3 access key id is its token's `id`, and its secret the SHA-256 of the token's `value`, so both come from one create answer
- Token `name` is its mark, unique by the engine's derived name and not by Cloudflare, and `policies` change in place, so the fence keeps the key pair
- Every field of a B2 application key is create-only, since no update call exists, so B2 holds no fence but the key's removal
- Lost create answers of an R2 token or a B2 key take the rule of credentials returned once: an unrecorded match deleted before a new create

## [08]-[BACKUP_AND_RESTORE]

- Every bucket, SeaweedFS's, RustFS's, and a hosted one's, backs up by the daily dated pass of the engine's transfer
- That pass writes each change once and lists each day's keys
- `weed filer.backup` backs up no bucket, since its sink records no delete, so a restore from it would bring back each deleted key
- Restore reads the backup alone into an empty destination bucket by the engine's transfer, which the share then takes in place of its source

## [09]-[UPGRADE]

- SeaweedFS and RustFS each hold their major per instance, 4 and 1 at this release, until a writer raises `major`
- Raised majors recreate the server from its new image over the same volume inside the window, after its newest backup
- Member releases that read no earlier release's volumes take their data by the engine's transfer into a new instance of the new major, as a move does
- R2 holds no major, since its vendor runs its own upgrades
