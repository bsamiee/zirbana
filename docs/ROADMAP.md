# [ROADMAP]

Extend [saved deployments](design/releases.md) beyond existing machines, PostgreSQL and published app images. Keep a serving process and its data available as the definition, capacity and runner change.

Paths start at `crates/` unless they name a repository root. `deployment/` means `crates/infrastructure/deployment/`. A future package starts with its first independently useful operation. The [contracts](design/) describe behavior in detail.

## [01]-[EXECUTABLE_CHANGES]

Deploy through one graph. `infrastructure/provisioning` orders changes, passes typed outputs, records each request and resumes it. Move named apply in `deployment/` onto it, then local apply, rollback, previews, promotion, moves and removal, and delete the order each of them keeps. Give each kind of resource its own time to become ready. Commit each app after its own routes, move traffic once its new path serves, and withhold what depends on a failure alone. Give each new machine, address and route a producer, and take its native identity and host key from the recorded result. Each effect reports its reason, interruption, cost, data impact and result.

Save every change in a plan. Extend `deployment/plan` from published images on existing hosts to new machines, networks, source builds, services beyond PostgreSQL, queues, streams and daemons. Include each host program's bytes, target platform, arguments and supervisor scope in the review.

Carry a build between runners. `containers/build` publishes a captured source by digest and `containers/registry` copies it. In `deployment/release`, publish to the declared `registry` so a second runner deploys without the checkout or another build.

Allow a team to select one app in `deployment/requests`, `cli/` and `infrastructure/mcp`. Carry the [selection](../crates/infrastructure/placement/README.md#02-selections) of `infrastructure/placement` through plans, claims and execution, and observe every running workload that holds capacity. Show the affected consumers of a shared service, including senders in other apps.

State and concurrency. Narrow the claims of `deployment/` from the environment to the addresses a change writes and reads, so unrelated apps deploy concurrently. Keep each resource's receipt, outputs, inputs and account in its record, and match a resumed plan to those records. Open the Google Cloud Storage, Azure Blob and PostgreSQL stores a definition names for state, in `deployment/accounts`. Add commands in `cli/` that move state between stores, change its readers and settle a request with a lost reply. Seal saved plans to those readers.

Ownership. The definition accepts `existing`, `adopt`, `aliases` and `protect` on every declaration that owns a native object. Honor `aliases` and `protect`, and extend `existing` and `adopt` beyond machines, disks, snapshots, addresses and networks, in `infrastructure/placement` and `deployment/retirement`. Show in the plan what `cloud/accounts` discovers in an account, with its owners, managed fields and conflicts, before adoption. Renaming a database updates its address, preserving the native ID. Removing its last consumer retains data and protection until the owner explicitly selects disposal.

## [02]-[OPERABLE_RELEASES]

These changes use the operation and recovery contracts above. Work on isolated client libraries and native operations can proceed in parallel.

Install a matching engine and create a project. Finish the npm, PyPI, NuGet and crates.io distributions in `sdks/` and `.github/workflows/`. Add `init` in `cli/` with working local and deployment definitions.

Continue deployment after the laptop disconnects. Run a controller and machine agent through `deployment/worker` and `hosts/service-manager`. Persist schedules, event cursors, deadlines and missed occurrences. Select a hosted controller when there is no machine.

Run a task on a schedule. In `definition/project` and `deployment/application`, accept a cron expression beside the release and new-database triggers. Record each occurrence with its output and exit status, and state what happens to a missed one.

Report deliveries through a destination outage. In `deployment/worker` and `messaging/jobs/postgres`, show each relay's current failure, pending work, conflicting receipts and last durable position per source. A machine restart must resume each route independently. Extend `deployment/requests/daemons` beyond status and restart to show versions, logs, restart history and partial changes across machines.

Replace a replica while serving traffic. Share replacement and recovery in `containers/docker`. Use native health and exit events, readiness, restart limits and separate traffic drain and termination budgets. Honor ordering and limits under launchd and systemd.

Promote one artifact set across environments. In `deployment/rollout` and `deployment/rollback`, support rolling, weighted and blue-green traffic shifts. Stop on failed analysis. Record the point beyond which a task, incompatible schema or data change prevents rollback. Judge compatibility per app, including after its machine was replaced. Remove containers and images once no retained release needs them.

Keep routes available through machine loss. In `deployment/ingress` and `networking/reverse-proxy`, reconcile a shared proxy per machine, redundant public endpoints, private origins behind NAT and healthy upstreams. Drain established connections before retirement. Move ingress to another machine, and withdraw the records of a machine its supplier no longer has.

Issue and renew certificates. In `networking/dns` and `networking/certificates`, create, delegate and transfer zones, support DNSSEC, RFC 2136 and provider records, perform ACME DNS challenges, publish the certificate and renew before expiry.

Apply network access grants. Derive cloud firewalls and host nftables rules in `networking/virtual-networks` and `hosts/machine`. Preserve operator access during changes. Make ingress, private links, fixed egress and provider charges visible.

Change a busy database safely. In `databases/postgres/schema`, add explicit renames, hazards approved per object, resumable backfills and a scratch database for hosted servers. Explain incompatible application versions.

Put a recovered database into service. Expose the recovery and name exchange of `databases/postgres` through `deployment/continuity`, `cli/` and `infrastructure/mcp`. Archive key-value stores through the `databases/valkey` snapshot. Add physical backup and WAL archiving to recover to a selected time, and verify recovery against declared targets. Schedule rehearsals and retention locks in `storage/backup`.

Deploy a merge from a clean runner. Split code-host operations into `infrastructure/code-hosts`. In `deployment/delivery`, pin engine and artifacts, use workload identity, report status and retire previews on GitHub, GitLab and Forgejo. Deploy separate previews at the same time.

Diagnose an outage without an attached client. In `observability/telemetry` and `observability/monitoring`, connect persistent collection, external probes, objectives, dashboards, alert delivery, silencing and status pages. Show missing series and delayed samples.

Rotate credentials while preserving service. Add an encrypted local store and cloud managers to `security/secret-stores`. Stage a new version, refresh dependent processes, record acknowledgments and retire the prior credential when the supplier permits.

Reconcile existing accounts. In `deployment/inventory` and `cloud/costs`, show field drift, observed ownership, resource imports, usage and incremental spend. Refresh independently of deployment. Mark a quantity or rate unknown when native evidence is missing.

Evaluate a declared operating policy. In `deployment/plan` and `deployment/inventory`, apply the same regional, cost and retention rules to discovered resources, proposed changes and the objects left after removal. Explain which objects lack evidence. Refresh the observations on which a selected change depends and show the age of all others.

## [03]-[DEFINITION_AND_DEVELOPMENT]

Definition and native extensions. Implement the [target interface](SHAPE.md) in `definition/project` and `definition/bindings`. Preserve typed app keys, source positions, omission and provider outputs. Add native resources with typed properties, import, replacement and drift. Give an explicit action a request identity and result. Keep transient values out of plans, reports and journals.

Pass values under the names a program reads. In `definition/project` and `deployment/application`, set environment variables of an app or container from resource outputs, plain settings and secrets. Name a secret as its store does and share it between apps. Select an existing Doppler project.

Give workloads storage and size. Mount declared volumes in processes and containers. In `hosts/machine`, format, mount and grow a declared disk that a volume or service instance uses. State memory and CPU per environment in its place rules, and memory, CPU, settings and volume per service instance. `infrastructure/placement` accounts for each of them.

Share a resource contract across independently packaged apps. Build on [single-resource readers and aggregate loading](design/definition.md#06-app_access) in `definition/configuration` and `sdks/`. A Python library and a TypeScript package should accept the connection their caller supplies without importing that app's generated file. Preserve producer and consumer roles when the library is published. Report a changed capability at its caller when regenerating.

Add C# and Rust definition discovery in `deployment/definition`. Extend scoped fixtures to C#, Rust and services beyond PostgreSQL so tests inherit the same grants, schema and extensions as a deployed app. Match teardown to the lifetime of the language's owning scope. Give each request in `deployment/requests` a typed answer, publish its schema in `infrastructure/mcp` and generate typed SDK calls from it. Automation clients observe progress, resume by operation ID and read partial results after a disconnect.

Development. In `deployment/development`, start one process and its dependencies, sync changed files, distinguish rebuilds from restarts and clone durable volumes for a new checkout. Show live resources and ownership in the dashboard. Work from the app directory and keep concurrent checkouts isolated.

Build and distribution. In `containers/build/ecosystems`, cover npm, Yarn, Bun, pip and Poetry using their native lockfiles. Accept the module that receives generated files from a Python app whose build backend does not state it. Translate application inputs to BuildKit LLB. The library already accepts a native solve request. Add per-platform builders and portable caches. In `containers/registry`, promote indexes by digest across hosted registries, retain references and transfer missing layers over SSH.

Extend [Rust subscriptions, workflow steps, signals and schedules](../crates/messaging/jobs/README.md) to the other SDKs, starting with [TypeScript and Python queue clients](design/jobs-and-streams.md). Start with a subscriber that reconnects at its durable position and reports expired history. Let a handler reject a job, delay its retry and decode a typed message. Preserve 64-bit offsets, headers and cancellation reasons through each language. A workflow resumed after a crash reuses recorded results and reports a changed sequence before repeating a side effect. Expose replay, dead letters, priority, batches, child workflows and per-key concurrency.

## [04]-[SUPPLIERS_AND_DATA]

New suppliers need a selectable account, capabilities, observed native state and a recoverable change path. Record which guarantees differ before moving data. The [provider](design/providers.md) and [movement](design/backup-and-movement.md) contracts apply to each implementation.

Compute. In `cloud/compute`, price bundled local disks where a supplier reports billable capacity and units. Keep unsupported shapes unpriced. Expose prepaid terms, renewal and cancellation. Add OVHcloud, Scaleway, Vultr and Linode with disks and networking.

Native clients. In `cloud/accounts` and the owning capability, use maintained SDKs and generate missing clients from published specifications. Keep pagination, asynchronous operations and error classification with the provider. Name accounts per supplier in the backend and environment, and override one per resource.

PostgreSQL. In `databases/managed-databases`, match extension versions, prerequisites, preloads and grants to the supplier's offer before ordering. Reconcile the result against the actual server catalog in `databases/postgres`. Cover schema, private access, jobs and recovery on DigitalOcean. Then let a deployment order RDS, Cloud SQL and Azure Flexible Server through the lifecycle the library has, and add Neon and Supabase. Connect over the declared private network, restrict sources and give apps the certificate authority of their server. Accept a database the team runs elsewhere from a secret, with its readers, queries and fixtures.

Extend the [named SQL queries](design/postgresql.md) available to Node and Python apps to Rust and .NET. Use `databases/postgres/statements` for catalog evidence and `definition/configuration` for each driver. Carry custom codecs, schema identity and evidence for nullability through generation. A changed signature, missing privilege or ambiguous overload must identify the app, database, file and offending expression. Cover an extension operator and an overloaded function with a custom result type. Keep the native transaction in the caller's hands.

Database continuity. In `databases/postgres` and `deployment/services`, coordinate standbys, read routing, failover, logical replication and change capture. Support major upgrades, scheduled repacking and partition retention. Report the acknowledged writes at risk for each replication mode.

Caches and key-value storage. In `databases/valkey` and `databases/managed-databases`, keep eviction policy separate from durable storage. Complete persistence, replication, clusters, hosted selection, transfer and recovery. Preserve key expiration and isolation.

Buckets. In `deployment/services` and `storage/object-storage`, provision app buckets on S3, R2 and Spaces, which the definition accepts, then add Google Cloud Storage, Azure Blob and B2. Add browser upload, signed access, lifecycle, object lock and an S3 interface for other protocols. Preserve version history and metadata or identify the loss before copying.

Data movement. In `deployment/services` and `storage/backup`, capture, copy, catch up, quiesce writers and switch connections. Include embedded databases on durable volumes. Set a recoverable destination and retirement policy for every store. Show the last reversible point.

Analytics and search. Add `databases/clickhouse` and `databases/search` for columnar ingestion, time series, retention, rollups, exports, text and vector indexes. Support hosted ClickHouse, OpenSearch, Meilisearch and Qdrant. Rebuild from checkpoints, catch up and swap indexes.

Messaging. In `messaging/brokers` and `messaging/jobs`, relay committed work to SQS, Pub/Sub, Service Bus, Cloudflare Queues and NATS. Support ordered streams on NATS, Kafka, Kinesis and Event Hubs. Persist offsets, deduplicate redelivery by event identity and show lag per consumer.

Networks and edge. Extend `networking/mesh-networks`, `virtual-networks` and `edge` for enrollment, plain WireGuard, private DNS, cross-account peering, private endpoints, load balancing, tunnels, CDN, signed playback and fixed egress. Support additional address ranges and IPv6 per network, and cache policy and purge per route. Reconcile routes before retiring the old path.

## [05]-[COMPANY_SERVICES]

Recover a marketplace payment after the supplier accepts it and the reply is lost. In `billing/payments`, commit the purchase intent with app data. Match a retry or a delayed webhook to the same supplier receipt before paying the seller. Carry that identity into catalog charges, usage and refunds.

Events and delivery. In `messaging/webhooks` and `messaging/notifications`, verify incoming events, record delivery attempts and support signed replay, suppression, domain records, mail, SMS and push. Make the application-facing operation return a durable receipt. An app can observe the same submission through a local capture or a supplier account. Redeliver a failed notification without repeating the purchase.

Identity and access. Deploy a provider for the `identity()` request. Add directory, organization, SSO, SCIM, device credentials and expiring operator access in `security/identity` and `hosts/ssh`. Coordinate relationship changes in `security/authorization`, API keys, limits and metering in `security/api-keys`, and private issuers and partner mTLS in `networking/certificates`. Make revocation delay observable. Preserve account links, access history and suppression lists through supplier changes.

Traffic and policy. In `networking/reverse-proxy`, enforce limits, WAF rules and bans. Verify image signatures and scan results in `containers/registry`. Export operator, directory and application events with actor and retention policy in `deployment/access`. Route model requests within provider, residency and cost limits in `networking/model-gateway`. Serve OpenFeature flags in `deployment/services` with measured propagation. Cover hosted and self-hosted choices where the service permits them.

## [06]-[FLEETS_AND_REGIONS]

Move one image-backed process from SSH to an existing cluster in `containers/kubernetes`. Keep its database address, switch traffic after readiness and restore the original process if the handoff fails. Preserve neighboring objects during adoption and removal. Extend to managed clusters and install K3s over SSH in `containers/k3s`. Add Fargate, Cloud Run, Container Apps and App Platform in `cloud/compute`. Report the workload features each target can preserve.

Move a live worker between machines and regions. In `messaging/jobs`, `deployment/worker` and `deployment/rollout`, stop new leases at the old owner, transfer outstanding work and cursor history, and fence that owner before the first claim at the destination. On interruption, resume the handoff from its receipt. Show which attempt or checkpoint holds up retirement.

Capacity. Use `infrastructure/placement` and `deployment/machines` for autoscaling, wake on request, evacuation, host patching and reboot budgets. Include GPU drivers, partitioning, quota and handover through `hosts/machine`. Charge retained and idle capacity to its owner.

Isolation. In `deployment` and `containers/sandboxes`, place cells and replicas within residency boundaries, route around lost regions and isolate untrusted code with controlled networking, pausing and pool reuse. On regional loss, fence the previous writer before accepting ledger entries elsewhere. Report the last recovered transaction and reconcile missing entries before reopening the failed region.

Devices and media. In `messaging/brokers` and `security/identity`, support MQTT, certificate rotation and staged fleet updates that halt on failure. In `messaging/jobs` and `networking/edge`, account for each upload, transcode, rendition and signed playback.

Use the [company scenarios](BRIEF.md) to connect these capabilities. A marketplace needs payment recovery and live connections together. A ledger needs a replayable outbox, regional isolation and a recoverable database. A team should be able to read its definition and plan to identify which guarantees its selected suppliers actually provide.
