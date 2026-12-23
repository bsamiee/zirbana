# [ROADMAP]

Make a reviewed deployment portable between machines and recoverable after interruption. Today `plan` describes a deployment and `apply` recomputes it. Rollback and removal already accept saved plans. The [current architecture](ARCHITECTURE.md) explains which parts can be reused.

Start with one PostgreSQL instance and one process that consumes its connection. Carry the same addresses through a new deployment, a resize, a release with no changes and removal of the app while retaining its data. This exercises shared ownership, native operations, data safety and traffic in one deployable example.

Paths start at `crates/` unless they name a repository root. `deployment/` means `crates/infrastructure/deployment/`. A future package starts with its first independently useful operation. The [contracts](design/) describe behavior in detail.

## [01]-[EXECUTABLE_CHANGES]

In `deployment/plan`, capture a database operation with its account, region, selected version, observed native ID, expected owner and requested size. Bind the document, state basis, release artifacts and engine version. Expose it through `deployment/requests`, `cli/` and `infrastructure/mcp`. A plan with unresolved observations can explain the missing information. Only an executable plan can authorize a change.

Apply and resume that operation in `deployment/hosted` and `deployment/provisioning`. Reopen the same account and compare the relevant live properties before mutation. Recover a lost reply by request ID or immutable resource identity. Preserve a pending outcome when the supplier cannot establish what happened. Stop a stale resize before dispatch and explain which observation changed.

Connect the process in `deployment/application`. Consume the database output by reference, resolve credentials during execution and select the image by digest. A database failure leaves the old process reachable. A retry skips completed effects and starts the remaining work. An app selection includes its required dependencies and identifies other users of shared resources.

Generalize from those operations. Move shared scheduling, typed outputs, event reporting and dependency selection to `infrastructure/provisioning`. Use it for local apply, deployment, promotion, previews, rollback, moves and removal. Preserve capability-specific observation and recovery. A provider SDK stays in its capability package. Each effect reports its reason, interruption, costs, data impact and result.

State and concurrency. In `infrastructure/state`, replace the environment-wide writer with claims for affected addresses, ordered journal entries and checkpoints. Include shared parents, readers and dependencies. A takeover fences later writes from the previous holder and reconciles in-flight effects. Unrelated apps can deploy concurrently. Add store transfer, reader changes, encryption for saved artifacts and native stores for Google Cloud Storage, Azure Blob and PostgreSQL. A transfer leaves one writer.

Ownership. In `definition/project`, `infrastructure/placement` and `deployment/retirement`, distinguish `existing`, `adopt`, `aliases` and `protect`. Discover objects in bulk and show managed fields and conflicts before adoption. Renaming a database updates its address, preserving the native ID. Removing its last consumer retains data and protection until the owner explicitly selects disposal.

## [02]-[OPERABLE_RELEASES]

These changes use the operation and recovery contracts above. Work on isolated client libraries and native operations can proceed in parallel.

Install a matching engine and create a project. Finish the npm, PyPI, NuGet and crates.io distributions in `sdks/` and `.github/workflows/`. Add `init` in `cli/` with working local and deployment definitions.

Continue deployment after the laptop disconnects. Run a controller and machine agent through `deployment/worker` and `hosts/service-manager`. Persist schedules, event cursors, deadlines and missed occurrences. Select a hosted controller when there is no machine.

Replace a replica while serving traffic. Share replacement and recovery in `containers/docker`. Use native health and exit events, readiness, restart limits and separate traffic drain and termination budgets. Honor ordering and limits under launchd and systemd.

Promote one artifact set across environments. In `deployment/rollout` and `deployment/rollback`, support rolling, weighted and blue-green traffic shifts. Stop on failed analysis. Record the point beyond which a task, incompatible schema or data change prevents rollback.

Keep routes available through machine loss. In `deployment/ingress` and `networking/reverse-proxy`, reconcile a shared proxy per machine, redundant public endpoints, private origins behind NAT and healthy upstreams. Drain established connections before retirement.

Issue and renew certificates. In `networking/dns` and `networking/certificates`, create, delegate and transfer zones, support RFC 2136 and provider records, perform ACME DNS challenges, publish the certificate and renew before expiry.

Apply network access grants. Derive cloud firewalls and host nftables rules in `networking/virtual-networks` and `hosts/machine`. Preserve operator access during changes. Make ingress, private links, fixed egress and provider charges visible.

Change a busy database safely. In `databases/postgres/schema`, add explicit renames, per-change hazards, resumable backfills and hosted execution. Carry the current `structure.lockTimeout` into the final schema API. Reobserve interrupted DDL and explain incompatible application versions.

Recover to a selected time. Add physical backup and WAL archiving in `databases/postgres`, restore into a separate destination in `deployment/continuity`, verify recovery against declared targets and switch writers explicitly. Schedule rehearsals and retention locks in `storage/backup`.

Deploy a merge from a clean runner. Split code-host operations into `infrastructure/code-hosts`. In `deployment/delivery`, pin engine and artifacts, use workload identity, report status and retire previews on GitHub, GitLab and Forgejo.

Diagnose an outage without an attached client. In `observability/telemetry` and `observability/monitoring`, connect persistent collection, external probes, objectives, dashboards, alert delivery, silencing and status pages. Show missing series and delayed samples.

Rotate credentials while preserving service. Add an encrypted local store and cloud managers to `security/secret-stores`. Stage a new version, refresh dependent processes, record acknowledgments and retire the prior credential when the supplier permits.

Reconcile existing accounts. In `deployment/inventory` and `cloud/costs`, show field drift, observed ownership, resource imports, usage and incremental spend. Refresh independently of deployment. Mark a quantity or rate unknown when native evidence is missing.

Evaluate a declared operating policy. In `deployment/plan` and `deployment/inventory`, apply the same regional, cost and retention rules to discovered resources, proposed changes and the objects left after removal. Explain which objects lack evidence. Refresh the observations on which a selected change depends and show the age of all others.

## [03]-[DEFINITION_AND_DEVELOPMENT]

Definition and native extensions. Implement the [target interface](SHAPE.md) in `definition/project` and `definition/bindings`. Preserve typed app keys, source positions, omission and provider outputs. Add native resources with typed properties, import, replacement and drift. Give an explicit action a request identity and result. Keep transient values out of plans, reports and journals.

Four languages. Add C# and Rust definition discovery in `deployment/definition`. Complete builders, fixtures, workers and automation clients under `sdks/` and `messaging/jobs`. A worker can enqueue through its app transaction. A client can resume an operation by ID and read partial results. Each fixture receives isolated data and releases it with the owning session.

Development. In `deployment/development`, start one process and its dependencies, sync changed files, distinguish rebuilds from restarts and clone durable volumes for a new checkout. Show live resources and ownership in the dashboard. Work from the app directory and keep concurrent checkouts isolated.

Build and distribution. In `containers/build/ecosystems`, cover npm, Yarn, Bun, pip and Poetry using their native lockfiles. Translate application inputs to BuildKit LLB. The library already accepts a native solve request. Add per-platform builders and portable caches. In `containers/registry`, promote indexes by digest across hosted registries, retain references and transfer missing layers over SSH.

Scheduled and durable work. In `messaging/jobs` and `deployment/worker`, share occurrence identity across restarts. Support priority, batches, child workflows, per-key rate and concurrency, cancellation and fair scheduling. Expose delayed or exhausted work and the effect of replay.

## [04]-[SUPPLIERS_AND_DATA]

New suppliers need a selectable account, capabilities, observed native state and a recoverable change path. Record which guarantees differ before moving data. The [provider](design/providers.md) and [movement](design/backup-and-movement.md) contracts apply to each implementation.

Compute. In `cloud/compute`, resolve regional billing meters for Google shared-core, C2, M1, M2 and custom N1, including memory and bundled disks. Keep unsupported shapes unpriced. Expose prepaid terms, renewal and cancellation. Add OVHcloud, Scaleway, Vultr and Linode with disks and networking.

Native clients. In `cloud/accounts` and the owning capability, use maintained SDKs and generate missing clients from published specifications. Keep pagination, asynchronous operations and error classification with the provider. Route account selection independently for each service.

PostgreSQL. Extend the DigitalOcean path to AWS RDS, Cloud SQL, Azure Flexible Server, Neon and Supabase in `databases/managed-databases`. Support offers, provisioning, settings, private connectivity, roles, schema, extensions, queues and recovery. Surface unavailable features before ordering.

Database continuity. In `databases/postgres` and `deployment/services`, coordinate standbys, read routing, failover, logical replication and change capture. Support major upgrades, repacking, reindexing and partition retention. Report the acknowledged writes at risk for each replication mode.

Caches and key-value storage. In `databases/valkey` and `databases/managed-databases`, keep eviction policy separate from durable storage. Complete persistence, replication, clusters, hosted selection, transfer and recovery. Preserve key expiration and isolation.

Buckets. Extend `storage/object-storage` across S3, R2, Google Cloud Storage, Azure Blob, Spaces and B2. Add browser upload, signed access, lifecycle, object lock and an S3 interface for other protocols. Preserve version history and metadata or identify the loss before copying.

Data movement. In `deployment/services` and `storage/backup`, capture, copy, catch up, quiesce writers and switch connections. Include embedded databases on durable volumes. Set a recoverable destination and retirement policy for every store. Show the last reversible point.

Analytics and search. Add `databases/clickhouse` and `databases/search` for columnar ingestion, time series, retention, rollups, exports, text and vector indexes. Support hosted ClickHouse, OpenSearch, Meilisearch and Qdrant. Rebuild from checkpoints, catch up and swap indexes.

Messaging. In `messaging/brokers` and `messaging/jobs`, relay committed work to SQS, Pub/Sub, Service Bus, Cloudflare Queues and NATS. Support ordered streams on NATS, Kafka, Kinesis and Event Hubs. Persist offsets, deduplicate redelivery by event identity and show lag per consumer.

Networks and edge. Extend `networking/mesh-networks`, `virtual-networks` and `edge` for enrollment, plain WireGuard, private DNS, cross-account peering, private endpoints, load balancing, tunnels, CDN, signed playback and fixed egress. Reconcile routes before retiring the old path.

## [05]-[COMPANY_SERVICES]

Events and money. In `messaging/webhooks` and `messaging/notifications`, verify incoming events, record delivery attempts and support signed replay, suppression, domain records, mail, SMS and push. Commit the intent with app data. On an unknown payment outcome, reconcile by supplier receipt before retrying. Connect catalog, meters, purchases and payouts in `billing/payments`. Keep local effects in captures or supplier test accounts.

Identity and access. Add directory, organization, SSO, SCIM, device credentials and expiring operator access in `security/identity` and `hosts/ssh`. Coordinate relationship changes in `security/authorization`, API keys, limits and metering in `security/api-keys`, and private issuers and partner mTLS in `networking/certificates`. Make revocation delay observable. Preserve account links, access history and suppression lists through supplier changes.

Traffic and policy. In `networking/reverse-proxy`, enforce limits, WAF rules and bans. Verify image signatures and scan results in `containers/registry`. Export operator, directory and application events with actor and retention policy in `deployment/access`. Route model requests within provider, residency and cost limits in `networking/model-gateway`. Serve OpenFeature flags in `deployment/services` with measured propagation. Cover hosted and self-hosted choices where the service permits them.

## [06]-[FLEETS_AND_REGIONS]

Execution. Add `containers/kubernetes` for existing and managed clusters and `containers/k3s` for installation over SSH. Adopt selected objects without taking ownership of their neighbors. Add Fargate, Cloud Run, Container Apps and App Platform in `cloud/compute`. Report the workload features each target can preserve.

Capacity. Use `infrastructure/placement` and `deployment/machines` for autoscaling, wake on request, evacuation, host patching and reboot budgets. Include GPU drivers, partitioning, quota and handover through `hosts/machine`. Charge retained and idle capacity to its owner.

Isolation. In `deployment` and `containers/sandboxes`, place cells and replicas within residency boundaries, route around lost regions and isolate untrusted code with controlled networking, pausing and pool reuse. State the failure and recovery limits for each data service.

Devices and media. In `messaging/brokers` and `security/identity`, support MQTT, certificate rotation and staged fleet updates that halt on failure. In `messaging/jobs` and `networking/edge`, account for each upload, transcode, rendition and signed playback.

Use the [company scenarios](BRIEF.md) to connect these capabilities. A marketplace needs payment recovery and live connections together. A ledger needs a replayable outbox, regional isolation and a recoverable database. A team should be able to read its definition and plan to identify which guarantees its selected suppliers actually provide.
