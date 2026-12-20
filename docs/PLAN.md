# Roadmap

The first release covers all ten companies in [the brief](BRIEF.md). The phases describe dependencies inside that release. A name in the SDK proves that a user can ask. A provider listing proves that an offer exists. A deployed service requires a running workload, a usable connection and an observed result after the next reconciliation.

## Phase 1 · Run one real backend

A developer can start the same app locally and deploy it to an owned Linux machine over SSH. The remote server must continue to serve requests when the controller disconnects. A change must preserve committed data, and the operator must be able to inspect the running system and recover from an interrupted change.

**The deployable path works.** The [guestbook](../examples/guestbook/backend.ts) builds a Node application, provisions PostgreSQL 19 and PgBouncer, applies a declared SQL structure and serves HTTP through a loopback listener. The named deployment has served a write and a subsequent read after CLI exit, a repeat apply, an app revision and a rejected replacement. Killing the controller during a database group replacement left enough information for a later apply to recover the original cluster. A corrected first boot also recovered the initialized volume. These results cover an owned Linux target with Docker. They establish neither a public endpoint nor disaster recovery.

| Surface | Available now | Boundary |
| --- | --- | --- |
| Definition | TypeScript and Python declaration hosts, shared document, generated app access in four languages | C# and Rust declaration hosts and cross-language worker packages remain open |
| Local | Plan and apply containers, daemons and app-owned services. Start app processes with `up` or use their connections with `exec` | A development session owns its transient resources. A local apply does not publish a release |
| Named | SSH, remote Docker, supervised programs, existing instance lookup, explicit Droplet creation and a persisted environment claim | Each target builds locally. No general immutable promotion, traffic switch or multi-host transaction |
| Services | PostgreSQL databases, roles, schema, settings and extensions, Valkey prefixes and ACLs, SeaweedFS buckets and Traefik routes | Service-specific operations. No generic hosted lifecycle or automatic transfer across machines |
| Capacity | DigitalOcean, AWS, Google Cloud, Azure and Hostinger evidence, architecture constraints and process placement | Availability, quota, cost and actual host capacity carry different evidence. Creating new capacity is specific to DigitalOcean |
| Networking | Docker bridges, service addresses, port publication, SSH forwarding, declared IP blocks and routes, DNS and peer observations | Network declarations and a peer listing do not create a VPC, issue a certificate or connect hosts |
| Observation | Named access, container logs, project metrics and OTLP export, PostgreSQL activity and wait evidence | A sample cannot provide alert history, traces or a backup |
| Recovery | Local and conditional object state, machine allocations, recoverable container replacement, queue leases and settlement | Restoring a prior process cannot restore changed rows, external effects or a deleted disk |

### What the working deployment establishes

A local apply records and reuses database ports and storage. A development session can consume the same app definition. Named apply keeps the server running after SSH closes. The operator can reach the app, run a command on a machine, use the database client and read logs. Container and database metrics have reached an OTLP collector. A live server reload preserved a connected client. The named plan detected an independently changed PgBouncer limit and apply restored it.

The deployment proof uses a Linux Docker host over SSH and a loopback listener. Provider inventory has wider coverage than the deployment proof. New cloud purchases, account-specific operations, the Mac guest, accelerators, Internet ingress, failover and recovery from lost storage each need independent evidence.

### Completion criteria

1. **Know what will run.** Resolve applications, inputs, image identity, per-process assignments, ports, service shares and unsupported operations from the same declaration. Keep reports useful when a provider, registry, database or state read fails. Never display an infeasible provisional assignment as scheduled.
2. **Change only what differs.** Compare native observations and effective defaults. Distinguish unchanged health probes, reloads, updates, restarts, builds, replacement, retirement and retained data. Name the cause and affected dependents. Report unknown evidence explicitly. Independent work must survive a failed sibling.
3. **Prove the boundary end to end.** Keep the local session, durable local services, Linux deployment, direct and pooled clients, failed rollout, interrupted controller, process exit status, sample timestamps and cleanup paths usable. Name the difference between an exercised runtime and a source-only integration.
4. **Keep the machine usable.** One Cargo build of a shared dependency per compatible feature set. One owner for each test resource. Clean cancellation, stable subsequent disk use, no orphaned sockets, test clusters, generated project trees or anonymous volumes. Keep the real examples small enough to follow from SDK through execution.

The remaining differences matter when deciding whether to deploy. A named plan describes placement, service images, PostgreSQL settings, extension proposals and observed pooler limits. It still cannot predict every app replacement or native SQL operation. A live server and a price catalog do not establish spare disk or available accelerator devices. The next release work must close those gaps before automated promotion.

## Phase 2 · Deliver and recover a release

Move from per-machine builds to one immutable set of source, manifests, images by platform, settings and schema identity. Reuse the same action data in plan and apply. Re-read state under the claim and reject a changed basis. Record each operation's intent, target, outcome and native receipt so a different controller can resume after a lost response. Include adoption, drift, explicit retirement, retained storage, stale ownership, import of earlier state and repair of incomplete operations.

Build a private service address and a stable public route. Stage a ready backend, switch new traffic, drain old connections and retain a useful recovery point. Combine DNS ownership, propagation, ACME, edge caching, tunnel and firewall policy with the release. Include reversible configuration, irreversible data effects and downtime in the plan. Expose the same operations through the CLI and agent API.

Own delivery from a code host. Turn a merge into a build and promotion, isolate previews and expire them, reconcile scheduled drift and explain changes in billed resources. Include logs, metrics, traces, exceptions, dashboards, availability objectives and alerts from the first release. Prove an isolated restore before relying on automated recovery.

## Phase 3 · Run across providers and networks

1. Select accounts independently by resource. Represent quotas, price units, currencies, offer restrictions, architectures, failure domains and actual stock. Bring creation, attachment, discovery, adoption, resizing, replacement and teardown to DigitalOcean, AWS, Google Cloud, Microsoft Azure, Hostinger, owned hosts and Incus. Include disks, snapshots, reserved addresses, images and boot actions. Avoid duplicate purchases after transport loss.
2. Place IP ranges, subnets and gateways with their owners. Reconcile route tables, DNS zones and records, peering, private access, security groups, NAT, fixed egress, load balancing and certificates. Use overlays, direct links and provider networks as independent choices. Preserve endpoints and address families across a move.
3. Place stateful workloads deliberately. Show disk, memory, CPU, acceleration, contention and locality. Keep separate app requests isolated unless the definition names a shared instance. Carry limits, cost and failure domains through to execution. Move an app to another host with its connections intact.

## Phase 4 · Keep data and work portable

- **PostgreSQL** — Resolve each requested release and its dependencies on the target. Plan lock modes, table rewrites, data checks, worker and connection headroom and maintenance windows. Add physical and logical replication, read-after-write positions, lag-aware routing, failover and slot recovery. Coordinate online movement with sequence synchronization, cutover and validation. Restore archived WAL to a chosen instant on an isolated volume. Plan concurrent maintenance, major conversion and extension compatibility from the live catalog.
- **Other stores** — Carry cache, durable key-value and object policy through held data, backup, restore and hosted moves. Complete immutable retention, lifecycle, public access and credential rotation. Add portable embedded, analytical, vector, time-series and search stores with native ingestion, exports, retention, rebuilding and recovery. Include change capture and feature flags.
- **Work** — Preserve transactions from application writes through sends, leases, renewals, results and retries. Finish independent queue and stream homes, durable steps, schedules, replay, backpressure, consumer offsets, poison-message recovery and online movement. Carry genuinely transactional behavior into each runtime's client.
- **Hosted forms** — Bind the same need to each native service only when creation, roles, credentials, limits, observation and a recoverable move work. Retain unsupported settings as a specific implementation gap.

## Phase 5 · Supply the company's interfaces

Ship declaration SDKs and worker libraries for TypeScript, Python, C# and Rust with the same identities, defaults and failure behavior. Keep generated app access independent from the declaration runtime. Provide named operations, expiring sandboxes, inspection and automation including MCP. Make the engine and native bindings available on the target platforms.

Deliver user, machine and device identity, federation, directory provisioning, authorization, secret rotation, operator audit, abuse controls, rate limits, intrusion response and image scanning. Supply API keys, usage accounting, inference routing and policy, incoming and outgoing webhooks, payments, signed events, email domain setup, SMS, push and notification delivery with replay and duplicate handling.

## Phase 6 · Grow without moving application code

Raise an installation into K3s. Carry readiness, service identity, private networking, storage, drain, autoscaling, placement constraints and disruption budgets through the transition. Add regional routing, residency, cells, evacuation and restoration. Complete GPU workloads, isolated execution, media delivery, signed playback, MQTT device ingress and staged updates.

Walk the ten companies through their actual growth events. Preserve the one-definition contract across languages and deployment forms, with recovery for each stateful move. A missing capability remains owned by its subject. No consumer should have to maintain an extra infrastructure project to finish the job.

## Reading order

Start with [product scope](BRIEF.md), [what a user writes](SHAPE.md) and [engine ownership](ARCHITECTURE.md). [Engineering decisions](STANDARD.md), [functional Rust](quality/functional-code.md) and [the Rust language reference](quality/Rust.md) govern implementation. The subject designs distinguish current behavior from the work still required.

| Work | Read together |
| --- | --- |
| Declare and run a backend | [Definition and generated access](design/definition.md), [processes and sessions](design/runtime.md), [Docker and builds](design/docker.md) |
| Deploy, observe and recover | [State and delivery](design/delivery.md), [observation](design/observation.md) |
| Place and connect | [Machines and placement](design/machines.md), [networks and names](design/network.md) |
| Store data and deliver work | [PostgreSQL](design/postgresql.md), [storage and movement](design/storage.md), [queues and streams](design/queues-and-streams.md) |
| Supply the company’s interfaces | [Integrations and identity](design/integrations.md) |
