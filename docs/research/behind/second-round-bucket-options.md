BASE: `eedd8a021c4d03cb7951aa9cac01a35ee189c1fc` · Draft blob: `5bcfd75bdc674f7518b26b67c56f87297fc0d506`

# Second round — Bucket options

**Verdict: `overturn`.** Retain named buckets, generated connection records, backend-owned public addresses, and vendor-native reconciliation. Redesign migration, retention, and browser access before adopting the drafted decisions.

The draft establishes a credible way to reach an object store. It does not establish that the same objects, access semantics, history, or recovery guarantees survive a change of store.

## 01 — Findings ranked by harm

### F1 · `fault` · `wrong-fact` · `bucket-options.md:183–205,304`

**The three-pass migration loses acknowledged mutations.**

Rclone's `copy` does not propagate deletions. Its `--update` implementation also treats equal-size objects within the modification-time tolerance as unchanged unless checksum comparison is enabled.

Independent execution of a state model produced these results:

| Mutation during migration | Result |
|---|---|
| Delete at destination | Old object resurrected |
| Delete at source | Old object remains at destination |
| Equal-length overwrite within timestamp tolerance | Old content retained |
| Source write completes after final listing | Object missing from destination |

These are consequences of the specified algorithm, not infrastructure failures. The earlier successful overwrite trial establishes only one ordering.

Rclone also requires explicit metadata handling. Even its `--metadata` option does not independently reconcile metadata-only changes.

Sources: [Rclone v1.76.0, `NeedTransfer`, lines 1695–1762](https://github.com/rclone/rclone/blob/v1.76.0/fs/operations/operations.go#L1695-L1762), [metadata semantics](https://rclone.org/docs/#metadata-support).

Replace [new-7]:

> A bucket move records both resource identities and its recovery state before transferring data. It prepares the destination, copies an initial inventory, fences source mutations including outstanding multipart uploads, reconciles the final inventory and metadata, verifies the destination, and transfers write authority once. Interrupted operations resume from their durable records. Returning to the source after destination writes constitutes another move.

Use rclone for transfer where its semantics suffice. Do not make it the authority over synchronization or cutover.

The strongest alternative is native continuous replication followed by a verified switch. It stands where supported across the selected pair of forms. Otherwise, a bounded interruption of writes is necessary.

### F2 · `fault` · `self-contradiction` · `bucket-options.md:197–204`

**Copying version contents does not preserve versioned objects.**

The proposed replay excludes delete markers, changes timestamps, and assigns different version IDs. A key whose latest state is deletion becomes readable again if only its historical contents are replayed.

The state model reproduced both failures: the deleted object returned `A`, and its original version ID resolved to nothing.

S3 assigns version IDs on upload. The consumer cannot supply the original ID using `PutObject`. [S3 PutObject API](https://docs.aws.amazon.com/AmazonS3/latest/API/API_PutObject.html).

Amend [new-7]:

> Versioned movement preserves current visibility, delete markers, historical contents, metadata, and retained-version relationships. Where a destination cannot preserve externally referenced version identities or the required retention history, the move is refused before modification.

A stable logical version identifier would solve the identity problem only if the product owned its translation from the first deployment. It cannot retrofit that guarantee onto arbitrary existing S3 clients.

For the ledger company, retaining old bytes is insufficient. Historical statements must still resolve through the identifiers recorded alongside financial transactions.

### F3 · `fault` · `wrong-fact` · `bucket-options.md:71–72,86–96,300`

**The proposed B2 lifecycle contradicts the declared expiration and versioning contracts.**

For `expire: '30d', versions: true`, B2 hides the current object after approximately 30 days and deletes it approximately 30 days after hiding. The physical retention can therefore exceed 60 days.

Likewise, `versions: false` does not disable B2 versioning. Superseded contents remain retrievable and billable until lifecycle processing removes them.

Source: [B2 lifecycle rules](https://www.backblaze.com/docs/cloud-storage-lifecycle-rules); provider v0.14.1, [`b2/templates.go:333–361`](https://github.com/Backblaze/terraform-provider-b2/blob/v0.14.1/b2/templates.go#L333-L361).

Replace the meanings preceding [new-5]:

> Expiration specifies a lifecycle policy, distinguishing current-object visibility from permanent removal of historical versions. Versioning specifies guaranteed historical retention, not merely the existence of vendor-generated versions. Each form reports its actual deletion timing and retained history. A form incapable of the stated contract is refused.

Also preserve or explicitly amend decision [468], which prohibits suspending versioning after enabling it. The draft silently drops that transition rule.

An additional retention guarantee for immutable records is necessary for regulated archives. Versioning alone does not provide it.

### F4 · `fault` · `naive-scope` · `bucket-options.md:103–111,294`

**One endpoint does not establish one upload contract.**

The Tunnel's body limit forces browser code that previously issued a single presigned `PUT` to switch to multipart upload. That contradicts BRIEF decision [70].

The limit is 100 MB on Free and Pro, while R2 supports single-part uploads approaching 5 GiB. [Cloudflare upload limits](https://developers.cloudflare.com/cache/concepts/default-cache-behavior/), [R2 limits](https://developers.cloudflare.com/r2/platform/limits/).

The R2 endpoint formula also omits jurisdiction. An EU-restricted bucket requires its jurisdiction-specific endpoint, and a location hint alone does not establish residency. [R2 data location](https://developers.cloudflare.com/r2/reference/data-location/).

Amend [new-2]:

> Each need emits connection properties for its resolved form and jurisdiction. Every supported form satisfies the documented portable object-operation contract, including multipart uploads and their limits. Planning names any placement or route form that cannot meet that contract.

Keep one endpoint for signing and sending requests. Do not introduce a second endpoint merely to compensate for incorrect routing.

### F5 · `fault` · `missing-join` · `bucket-options.md:145–154,236–243`

**Routes cannot derive every browser origin.**

The developer platform's customers and the tenant SaaS's customer-owned domains exist as runtime data. Neither appears in the static definition.

There is also a finite representation problem. Backblaze permits 100 CORS rules per bucket and fewer than 1,000 bytes per rule. The draft's public bucket with 100 distinct route origins generates 101 rules.

B2's documented native CORS operation set excludes S3 `POST`. R2 likewise does not support HTML-form presigned POST uploads.

Sources: [B2 CORS rules](https://www.backblaze.com/docs/cloud-storage-cross-origin-resource-sharing-rules), [R2 presigned operations](https://developers.cloudflare.com/r2/api/s3/presigned-urls/#supported-operations).

Replace [new-3]:

> Browser access distinguishes permission to perform an object operation from browser-origin policy. The engine derives origins where the definition holds them and supports independently established origins where it does not. It deduplicates and packs equivalent rules within each vendor's limits. The portable presigned upload contract uses supported PUT operations, with multipart initiation and completion handled by the server.

The strongest reduction is origin-independent CORS for deliberately issued bearer URLs used without ambient browser credentials. Authorization remains established by the signed operation. Where an application requires an origin restriction, that restriction is an independent fact and cannot be deleted merely to reduce vocabulary.

### F6 · `fault` · `self-contradiction` · `bucket-options.md:61,140,174,194,206`

**Address stability is confused with availability and freshness.**

The worked shop changes its hostname from `images.shop.example` to `cdn.shop.example`. Existing stored URLs consequently stop resolving unless the old hostname remains served.

The proposed R2 cutover also removes the existing record before the replacement becomes active, directly contradicting the stable-address promise.

Finally, respecting `Cache-Control` does not prevent stale overwrites or deleted objects from remaining accessible. Cloudflare explicitly documents this outcome. [R2 consistency model](https://developers.cloudflare.com/r2/reference/consistency/).

Amend [new-1]:

> A public address belongs to its logical bucket independently of its physical form. An intentional address change retains or explicitly retires existing aliases. A move verifies destination TLS, routing, and content before publishing the new origin. Cached access has a stated freshness contract distinct from direct S3 access.

A stable engine-owned delivery endpoint is the stronger alternative where native custom-domain replacement cannot provide the required continuity. Its additional latency, transfer cost, and failure domain must be compared with native delivery.

### F7 · `fault` · `coupling` · `bucket-options.md:212–221`

**Vendor buckets do not establish independent failure boundaries.**

Backblaze holds account-wide spending caps and bucket limits. R2 holds account-wide management API limits. A credential per need does not isolate those resources.

The SeaweedFS disk reserve also protects neither independent restores nor another bucket's ability to accept writes. The flag marks volumes read-only when the threshold is reached; it establishes no per-bucket allocation.

Sources: [B2 caps](https://www.backblaze.com/docs/cloud-storage-create-and-manage-caps-and-alerts), [R2 limits](https://developers.cloudflare.com/r2/platform/limits/), [SeaweedFS 4.55, `weed/command/server.go:73–74`](https://github.com/seaweedfs/seaweedfs/blob/4.55/weed/command/server.go#L73-L74).

Replace [new-8]:

> Every bucket resolves an instance, capacity boundary, and recovery boundary. Plans state shared limits, backup dependencies, and failure domains. Independent restoration or capacity guarantees require independently enforceable boundaries. Machine disk reserves remain a separate capacity measure.

Economical sharing stands. Row [05]'s unconditional `Yes` does not.

### F8 · `fault` · `missing-join` · `bucket-options.md:98–99,261,304`

**Neither the cluster representation nor an ordinary bucket copy establishes recoverability.**

A StatefulSet supplies stable workload identity and storage attachment, not data replication or independently recoverable backups. [Kubernetes StatefulSets](https://kubernetes.io/docs/concepts/workloads/controllers/statefulset/).

SeaweedFS's `s3.lifecycle.run-shard` persists cursors and requires the S3 gRPC endpoint in addition to its filer access. The draft mentions the master's Service alone. [SeaweedFS 4.55 lifecycle command](https://github.com/seaweedfs/seaweedfs/blob/4.55/weed/shell/command_s3_lifecycle_run_shard.go#L35-L94).

Furthermore, the release and recovery findings in `behind/second-round-delivery.md` and `behind/second-round-shape-whole.md` preclude treating synchronization of an active backup repository as a verified recovery generation.

Amend [new-4] and [new-7]:

> Lifecycle execution retains its progress, reports incomplete passes, and reconciles independently of process restarts. Backup generations are published only after their required contents and recovery dependencies have been verified. Active coordination records and native backup repositories retain their required mutation semantics.

R2 retention locks prevent overwrites and deletion, so they cannot indiscriminately protect mutable state or an active pgBackRest repository. [R2 bucket locks](https://developers.cloudflare.com/r2/buckets/bucket-locks/).

### F9 · `structure` · `tame-landing` · `bucket-options.md:62,179,300–302`

**The capability resolver remains too coarse.**

At BASE, `crates/resolver/src/parts.rs:87–104` selects hosted forms by category. The shop therefore cannot place invoices on B2 while placing product images on R2, even though only invoices require versions.

Its generated physical names also lack a stated length bound. Both services impose a maximum of 63 characters; B2 additionally imposes a six-character minimum and global uniqueness. [B2 naming rules](https://www.backblaze.com/docs/cloud-storage-buckets), [R2 naming rules](https://developers.cloudflare.com/r2/buckets/create-buckets/).

Amend decisions [188], [464], and [531]:

> Form selection resolves at the instance boundary, with category defaults. The selected form satisfies each served request's capabilities. Physical resource names are derived within the vendor's naming constraints and persisted independently of logical identities.

This matters more than adding another bucket option.

## 02 — What stands against the alternatives

| Form proposed | Strongest alternative | Verdict |
|---|---|---|
| Named shared bucket | Prefixes in one bucket | Named bucket stands; prefixes do not independently establish lifecycle and recovery boundaries |
| One signing endpoint | Separate internal and browser endpoints | One endpoint stands where both callers can reach it |
| Vendor-native configuration | S3 management calls everywhere | Native configuration stands; B2 exposes settings unavailable through equivalent S3 calls |
| Backend-owned public address | Vendor-generated public URLs | Backend ownership stands; cutover design does not |
| Derived origins | Explicit browser-origin relationships | Derivation stands only for origins actually held by the definition |
| Rclone transfer | Native replication | Select by supported transfer and recovery semantics, not one universal algorithm |

The provider source confirms B2's native `cors_rules`, `lifecycle_rules`, and `bucket_ids`, and Cloudflare's lifecycle, CORS, and custom-domain resources. R2's authentication documentation now explicitly describes programmatic bucket-specific API tokens, narrowing the unanswered question at line 358 to live provisioning. [R2 authentication](https://developers.cloudflare.com/r2/api/tokens/).

## 03 — The ten companies

| Company | Remaining bucket-related gap |
|---|---|
| Marketplace | Stale or resurrected listing images during moves |
| Tenant SaaS | Independent residency, runtime customer origins, tenant routing |
| AI product | Durable object references and metadata across index-store moves |
| Ledger | Immutable retention, historical identity, coordinated restoration |
| Device fleet | Reliable large uploads and firmware publication |
| Media pipeline | Signed playback, CDN policy, uninterrupted delivery |
| Analytics product | Expiration semantics and independently recoverable replay data |
| Mobile backend | Upload limits and portable multipart behavior |
| Shop | Stable image URLs and independently placed invoice retention |
| Developer platform | Arbitrary customer origins, account-level limits |

The shop can begin with SeaweedFS. Its move to B2 must preserve invoice history, drain outstanding uploads, reconcile deletions, verify all destination contents, and publish new connection records before retiring the source.

The **ledger** is the strongest contrary company. It fits the initial single-machine design, but the very first move of versioned statements can invalidate database references to historical objects. More machines and unchanged application declarations do not repair that lost relationship.

## 04 — Decisions, trials, and standing

Confirmed latest GitHub releases: SeaweedFS 4.55, Traefik v3.8.0, rclone v1.76.0, Cloudflare provider v5.29.0, Backblaze provider v0.14.1, and RustFS stable 1.0.6. RustFS's newest prerelease and operational parity remain unverified.

The installed `rclone version` returned v1.76.0. The independent Python state model executed successfully and reproduced the migration failures described above. It also calculated 60 days of earliest physical retention under the proposed B2 versioned policy and 101 CORS rules against B2's limit of 100.

These were **logical counterexamples**, not live object-store measurements.

Replace the relevant STANDARD section 08 rows:

| Row | Replacement |
|---|---|
| [169] | Verify SeaweedFS's signed management operations and read-back convergence. Hosted configuration uses the supported vendor provisioning interfaces. |
| [192] | Typed refusals identify the affected bucket, unsupported operation or retention requirement, and resolved form. |
| [194] | Establish recoverable bucket moves, portable connection and upload semantics, version identity, independent recovery boundaries, and regional placement before accepting growth parity. |

Row [191], which the draft proposes narrowing, is absent at BASE.

Affected DESIGN decisions include [188], [265], [281], [334], [464]–[468], [525], and [531]. The migration contract must also reconcile with the existing section 15 prohibition on inferred moves and the independently reviewed release model.

Specific spec contradictions remain at `BRIEF.md:304`, `SHAPE.md:221–224,336–342,441–453`, and `DESIGN.md:1131`.

No repository files, images, vendor resources, or machine configuration changed. No production-code breaks were applied in this draft review.

**Unverified:**

- Migration enforcement: disposable source and destination buckets, `rclone copy`, `rclone sync`, `rclone check --download`, concurrent PUT/DELETE operations, multipart completion, and version inventory comparison.
- B2 public delivery and CORS under Full (strict): real disposable domain, preflight and signed operation tests.
- Cluster recovery: `kubectl delete pod`, persistent-volume inspection, lifecycle CronJob completion, independent backup restoration.
- SeaweedFS reserve: isolated disk exhaustion with concurrent PostgreSQL writes.
- R2 token provisioning and domain cutover: disposable account-scoped resources, real Terraform plan/apply/read-back.
- The archived resource-consumption measurements and RustFS equivalence were not independently reproduced.

The read-only execution environment prevented writing the scratch report and conducting infrastructure-mutating trials. This message is the complete report.