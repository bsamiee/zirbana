BASE: `cfe6a82690fdf8c8b37cddc2ede99cd905f9861d`  
TARGET: `docs/research/growth.md`  
MODE: `draft / adversary`

# 1. Verdict — `overturn`

The consumer-facing direction stands. Environment-level placement, unchanged app declarations, derived service addresses, and declared data moves are the right abstractions.

The underlying design does not stand. It treats several independently failing systems as one environment without defining the boundaries of scheduling, routing, recovery, resource ownership, or data consistency. These are structural deficiencies, not implementation details to settle during the cluster phase.

Open row [194] must remain open.

# 2. Findings, ranked by harm

### F1 — `fault / naive-scope` — Data movement can silently lose data

`growth.md:251–271,429`; decisions [123], [342], [450].

Zero replication lag does not establish that a destination contains everything the source contains.

PostgreSQL logical replication omits large objects, DDL and ongoing sequence changes. Initial table synchronization must also complete. An object store's lazy migration is not equivalent to replication: Cloudflare Sippy can retrieve a previously deleted object again and does not preserve every metadata property. [PostgreSQL replication restrictions](https://www.postgresql.org/docs/19/logical-replication-restrictions.html), [Sippy](https://developers.cloudflare.com/r2/data-migration/sippy/).

The proposed source retention is also misleading. Once the destination accepts writes, the stopped source is no longer a valid rollback target.

**Replace [new-14]:**

> `move(<part>, <name>?)` declares a move of stored data. The engine records the source and target identities independently of subsequent definition changes. Each pair of forms supplies a transfer method, verifies initial synchronization, fences source writes, verifies final synchronization, changes connections, and resumes writers against the destination alone. Interrupted moves resume from durable recorded state. Removing an unfinished move is refused. A completed move retains its source until destination recovery has been verified. Returning to the source after destination writes requires another move.

Physical replication is stronger for compatible PostgreSQL installations. Logical replication and dump/restore remain alternatives where the destination requires them. No universal online migration exists.

**Evidence correction:** The recorded PostgreSQL trial used an overridable read-only setting, not the proposed production fence. The Valkey trial returned `READONLY` 25 times; line 429 incorrectly says writes continued successfully.

### F2 — `fault / wrong-fact` — Hosted forms weaken the contracts they replace

`growth.md:236–247,427`.

Upstash documents eventual consistency, asynchronous replication, last-writer-wins conflict resolution, and the retirement of strong consistency. This does not establish the exclusive leases and locks required of kept KV and streams. Its eviction policy also differs from decision [263]. [Upstash consistency](https://upstash.com/docs/redis/features/consistency), [eviction](https://upstash.com/docs/redis/features/eviction).

Neon PostgreSQL 19 cannot presently satisfy the archive-retention decisions through the stated pg_partman dependency. Installing pgmq as SQL does not remedy that. Upstream provides a [versioned SQL installer](https://docs.rs/pgmq/0.33.7/pgmq/install/fn.install_sql_from_embedded.html), so an engine-maintained installer is unnecessary.

A stronger Redis-protocol candidate is Redis Cloud, which documents LRU, no-eviction, `XACKDEL` and periodic AOF persistence. Its actual consistency and migration behavior still require verification.

**Replace [new-13]:**

> Every hosted form serves one category and preserves its connection, data, isolation, retention and durability contracts. A move preserves the held major. Hosted queues use upstream versioned installation where extension installation is unavailable, and enter only once archive retention is established. Forms that lack a declared or contractual capability are refused by name before modification.

One `upstash.redis()` serving three categories also contradicts decisions [164] and [169]. Vendor builders must identify their category unambiguously.

### F3 — `structure / missing-join` — The network has no allocation or ownership boundary

`growth.md:153–162,409`; decision [190].

Distinct backends can join the same pre-existing tailnet. The fixed `/16` provides only 256 machine subnets, and repeated prefixes are interpreted by Tailscale as redundant paths to one network rather than distinct environments.

More importantly, the pinned Terraform provider states that [`tailscale_acl`](https://github.com/tailscale/terraform-provider-tailscale/blob/v0.30.0/docs/resources/acl.md) manages the complete tailnet policy. Independent backend reconciliations cannot each own that resource.

**Replace [new-4]:**

> The engine allocates persistent, non-overlapping network ranges within the connected routing domain, including ranges occupied during a scheduling migration. The tailnet policy is reconciled at tailnet scope, preserving unrelated allocations and policy. Environment connectivity is derived from its own allocated ranges. Exhaustion and conflicts are detected at planning.

Tailscale remains the member. Choosing another VPN does not remove the allocation and ownership problems.

The restart recipe also fails its own trial: `growth.md:161` reports Docker restoring containers before the proposed unit runs. Moby restores them internally during daemon initialization. Establish network readiness as a workload prerequisite instead of attempting to interpose an after-Docker unit. [Moby 29.10.1 source](https://github.com/moby/moby/blob/docker-v29.10.1/daemon/daemon.go#L545-L649).

### F4 — `decision / self-contradiction` — Separate regional environments do not establish residency

`growth.md:275–290,322,431`; decision [161].

The worked company's regional requirement is explicitly abandoned to application code. Linear requires one public domain, global authentication and workspace-directed regional routing. Notion requires storage and processing to remain in the workspace's assigned region. [Linear engineering](https://linear.app/now/how-we-built-multi-region-support-for-linear), [Notion engineering](https://www.notion.com/blog/enabling-multi-region-data-systems-at-notion).

The proposed backup configuration can violate that requirement even if every machine is correctly placed. Backblaze fixes data residency at account creation; two regions require separate accounts. [Backblaze regions](https://www.backblaze.com/docs/en/cloud-storage-data-regions).

**Replace the residency portion of [new-15] and amend [161]:**

> An environment is a deployment and data boundary. A route may reach multiple environments through one authoritative tenant or cell placement rule. A stated residency boundary applies to stores, backups, jobs, observation and replication as well as application machines. Geographic proximity does not override residency.

The tenant-to-environment mapping is an irreducible product choice. Machine region cannot derive it.

### F5 — `fault / self-contradiction` — The worked cluster cannot satisfy its own server rules

`growth.md:73–75,213,227,419,431`.

Size three contains two FSN1 machines and one NBG1 machine. The draft simultaneously demands three servers and servers in the majority region.

K3s's [distributed-cluster documentation](https://docs.k3s.io/networking/distributed-multicloud) requires co-located embedded-etcd servers in this deployment form. Etcd also requires a majority to change membership. Promoting an agent cannot recover a lost single-server datastore.

**Replace [new-9]:**

> Start embedded etcd at the first server. Derive one server where fewer than three eligible machines share a supported server location, otherwise three. Retain established members and change membership sequentially while quorum holds. An independently retained snapshot and original server token permit recovery when quorum is lost.

Three servers are not regional disaster recovery. Independent regional clusters remain necessary for that failure domain.

### F6 — `fault / wrong-fact` — Kubernetes Jobs do not preserve `keep`

`growth.md:215–228,423`; `crates/types/src/keep.rs:31–82`.

A Job can start a program twice even with one completion and `restartPolicy: Never`. Its default retry limit is six. A terminal Job cannot be revived merely by extending its deadline. TTL-zero cleanup also destroys the execution record that reconciliation needs. [Kubernetes Jobs](https://kubernetes.io/docs/concepts/workloads/controllers/job/).

The activity rule changes from received bytes and engine acts to connection counting, contradicting `DESIGN.md:1061–1065` and `crates/planner/src/deadline.rs:26–47`. A continuously used connection can carry substantial traffic while adding no connection.

**Replace [new-11]:**

> Preserve execution identity, start intent, restart policy, attempt count and absolute expiry independently of the supervisor. Use Jobs for finite executions whose contract permits replacement, non-replacing Pods for never-restart executions, and workload controllers for continuous workloads. Persist terminal state independently of object cleanup. Activity renewal preserves its declared meaning across scheduling forms.

This requires lifecycle reconciliation, not merely a table translating Docker fields to Kubernetes fields.

### F7 — `depth / coupling` — Shared database limits remain unaddressed

`growth.md:309–313,487`; decisions [109], [484].

The tenant SaaS's API and billing databases share one disk, WAL budget, server capacity and restore point. `queue-model.md:178–208` establishes precisely this coupling. Moving them into databases on one Neon branch preserves it.

**Amend [109]:**

> A derived instance has a named resource and restore boundary. Requests sharing an instance are listed with the limits and recovery operations they share. Independent data recovery requires independent instances. Shares deliberately joined by one transaction remain together.

Retain inexpensive sharing where the company accepts the boundary. Do not imply that separate databases or credentials provide independent recovery.

### F8 — `fault / wrong-fact` — Memory-only placement is not equivalent scheduling

`growth.md:132–149,403–405,431`.

`NodeResourcesFit` operates on allocatable resources and reservations, not nominal machine memory. The Kubernetes default topology constraints are soft preferences with hostname and zone skew values of three and five. They guarantee neither the draft's replica distribution nor its scale-down order. [Kubernetes resource management](https://kubernetes.io/docs/concepts/configuration/manage-resources-containers/), [topology spread](https://kubernetes.io/docs/concepts/scheduling-eviction/topology-spread-constraints/).

**Replace the placement guarantee of [new-1]:**

> Both scheduling forms enforce resolved capacity, resource reservations, allowed machines and volume affinity. The engine derives equivalent placement intent, using deterministic ordering for Docker and explicit scheduler constraints for Kubernetes. Observed Kubernetes assignments enter state.

Also specify that a thing's own `on` overrides the environment default. Intersecting two hard constraints would invalidate the existing example at `SHAPE.md:302–309`.

Process limits, storage capacity and GPUs belong in this model before placement is finalized.

### F9 — `fault / naive-scope` — DNS discovery is not service availability

`growth.md:168–181,411`.

Glibc can reorder returned addresses; the draft's successful DNS-ordering experiment does not establish behavior for every caller. Its offline-machine detection also measures peer control-plane connectivity, not service readiness.

Additionally, a vendor hostname cannot always be hidden behind an internal alias. PostgreSQL hostname verification requires the connection name to match the certificate. [glibc source](https://github.com/bminor/glibc/blob/glibc-2.42/nss/getaddrinfo.c), [PostgreSQL TLS](https://www.postgresql.org/docs/19/libpq-ssl.html).

**Replace [new-5]:**

> The logical identity and output shape of each `needs` key remain stable. Concrete connection values are derived from the resolved form. Health-aware endpoints handle distribution and withdrawal; DNS convergence, connection draining and reconnection are separate operations. A changed connection value causes an engine-managed release where necessary.

Keep CoreDNS. Reject DNS ordering as a load-balancing guarantee.

### F10 — `fault / missing-join` — Edge selection belongs to hostnames, not machines

`growth.md:186–205,413–417`.

Adding a privately addressed machine to an existing public Cloudflare route should not introduce another ingress form. The existing proxy can reach its replicas privately. A Tunnel CNAME cannot coexist with the route's A/AAAA records at the same hostname. [Cloudflare DNS restrictions](https://developers.cloudflare.com/dns/manage-dns-records/troubleshooting/records-with-same-name/).

A healthy Tunnel connector also does not establish a healthy application.

**Amend [new-6] and [new-8]:**

> Select the edge form once per hostname. The selected ingress reaches eligible replicas independently of their public addresses. Tunnel connectors provide transport redundancy; application health, proxy health and external reachability are measured separately.

DNS-only failover and proxied-record retries remain best-effort forms, not equivalent to health-based traffic steering.

### F11 — `structure / omitted-caveat` — Spegel is not a durable release registry

`growth.md:214,224,421`; decision [180].

Two image-bearing nodes cannot exist in a single-node cluster. Losing both seed nodes also loses the only copy of rollback images under the proposed design.

[K3s documents Spegel](https://docs.k3s.io/installation/registry-mirror) as a stateless distributed mirror.

**Replace [new-10]:**

> Retain immutable release and rollback artifacts independently of live cluster nodes. Seed up to two eligible nodes and use the embedded mirror for distribution. Restore unavailable digests from the retained artifacts.

No consumer registry row is required. Durable artifact retention is.

# 3. The ten companies

The worked tenant SaaS progresses through ordinary compute placement, but its database move, regional routing, recovery and isolation contracts fail.

| Company | First growth requirement that remains unserved |
|---|---|
| Marketplace | Regional read replicas and service identity |
| Tenant SaaS | Workspace-directed routing on one domain |
| AI product | GPU placement and vector-store migration |
| Ledger | Independently recoverable cells and fenced failover |
| Device fleet | MQTT, QUIC and connection identity |
| Media pipeline | Resource-constrained worker pools and interruption handling |
| Analytics product | Stream and analytical-store migration |
| Mobile backend | Independently placed data shards |
| Shop | Regional evacuation preserving authoritative writes |
| Developer platform | Cell placement across regions and shared network ownership |

The ledger is the strongest counterexample. Distributing its API over several regions while retaining one writable primary provides reach, not regional recovery. Routing cannot compensate for an unavailable primary, and restoring a shared instance can rewind unrelated applications.

# 4. Trials and evidence

The following calculations ran independently with Python, exiting successfully:

| Case | Result |
|---|---|
| Worked size-three topology | FSN1: 2; NBG1: 1 |
| Three-voter cluster after majority-region loss | 1 survivor; 2 required |
| One-voter cluster after server loss | 0 survivors; 1 required |
| Adding a voting member to a degraded three-member quorum | 2 available; 3 required if membership becomes four |
| Fixed `10.210.0.0/16` allocation | 256 `/24` networks |
| Seventeen cells of sixteen nodes | 272 nodes; 16 beyond capacity |
| Neon at 0.25 CU continuously | 182.5 CU-hours per 730-hour month; 100 CU-hours lasts 16.67 days |
| Upstash polling every five seconds | 518,400 commands per 30 days |

The pricing arithmetic stands against the retrieved [Neon](https://neon.com/docs/introduction/plans) and [Upstash](https://upstash.com/pricing/redis) plan tables. Those calculations do not prove actual polling behavior.

The draft's archived Docker, K3s and migration measurements were **not reproduced**. Its referenced `scratchpad/agents/growth/` evidence directory was unavailable in the supplied scratch location.

# 5. What stands and what changes

Accept environment-scoped replica counts, process references under `needs`, derived placement, explicitly declared moves, Tailscale, and embedded registry distribution as directions. Retain [new-7]'s centralized certificate ownership as a candidate; the cluster issuer and renewal path still need verification.

`servers` should stay absent unless the consumer has an actual control-plane placement requirement. `move()` is not redundant: it expresses consent to transfer data that a placement change alone cannot express.

The proposed public changes affect `document`, the resolver, planner, generated schema and language builders, accessor generation, executor and drivers. The principal corrections are to execution contracts and ownership boundaries, not additional consumer types.

**Replace open row [194]:**

> Growth retains app declarations and application code across machines, clusters, hosting forms and regions. The growth design must establish resource-aware placement, routing-domain ownership, lifecycle parity, recoverable data movement, hosted-form contract parity, durable release artifacts, and tenant or cell-directed regional deployment. Each capability is decided and tested before its implementing phase.

Open row [165] remains partially resolved. Central certificate ownership stands as a direction; multi-origin and Tunnel behavior have not been proven end to end.

**Spec contradictions requiring reconciliation:** `BRIEF.md:110–127,195–212`; `SHAPE.md:104–112,148–159,282–295,324–336`; `DESIGN.md:619–625,673–698,1061–1065,1208–1216`.

**Breaks before and after:** Not applicable to this read-only draft review.

**Unverified:**

- Stateful moves with large objects, concurrent structure changes, active leases and interrupted cutovers. Test the source and destination catalogs, subscription synchronization state and post-recovery contents.
- Hosted queue installation, versioned upgrades and retention through real Neon sessions.
- Hosted Redis lock, lease, durability and consumer-group contracts through concurrent clients and documented failover cases.
- K3s majority-loss recovery and three-to-one shrink, verifying members and recovery through `kubectl get nodes` and `k3s etcd-snapshot ls`.
- Cold reboot, Docker and Tailscale restart ordering, and private-to-public routing through `dig` and service-level probes on joined machines.
- Release recovery after all image-seed nodes disappear.
- The remaining vendor costs, historical measurements and cited release-source claims that were not independently rechecked.

No repository edits, image pulls, removals or live infrastructure mutations were made. The read-only filesystem prevented a scratch report write; this message is the complete report.

