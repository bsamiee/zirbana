# One definition for the company

Zirbana (زیربنا, infrastructure) is an SDK and a Rust engine for a company building its backend from scratch. A team writes its application and declares what it needs. Zirbana builds, places, runs, observes and changes the system. Development, delivery and operations use the same declaration.

A single entry point can import ordinary modules. The team never needs a second infrastructure program, provider plug-in, Compose stack, Dockerfile, service unit, migration sequence or vendor console recipe. The engine owns the lifecycle through the real runtimes and each vendor's SDK or specification. Terraform, OpenTofu, Pulumi, Alchemy and Aspire are useful design references. None runs inside the product.

## What stays true as the company grows

- Application code names a need and receives a typed interface. Environment choices determine where and how to meet it. Adding hosts, moving to K3s, opening another region or switching between self-hosted and managed service keeps that interface.
- The engine must preserve identity, data and access during a move. Expose downtime, costs, recovery and unsupported options before mutation. A change that can only lose data is a refusal.
- Requests are independent by default. Sharing a server, limit or failure domain requires an explicit choice. Model the real limits and capabilities of free and personal plans as carefully as paid plans.
- Machine facts and configuration live in code. Resolve references to secrets at the point of use. Keep application storage, engine state and recovery storage separately selectable.
- A developer can try a service for a bounded lifetime, run a project locally, inspect a change, deploy it, recover an interrupted operation and reach a running service by name.
- TypeScript, Python, C# and Rust users get the same contracts. A generated, ignored app file exposes requested values in the app's language. Only programs doing background work need the worker library at runtime.
- The installed catalog supplies current releases, including prereleases. Plan data format changes and recovery explicitly. Resolve desired schema against observed structure. Preserve durable data across engine upgrades.

## What a team should have to write

These are release requirements. A bare request must be complete. For example, `postgres()` asks for an isolated, running database with credentials, storage and a typed connection. Its name in the app determines how the app reaches it. An environment can explicitly share a server, put it elsewhere or select a hosted implementation. A team never edits the app to finish a platform change.

| A team wants to | The team supplies | Zirbana owns |
| --- | --- | --- |
| Add an app or reach another one | One app value, or one key in `needs` | Build inputs, process identity, discovery, configuration and language-specific access |
| Add capacity or change scheduling | A machine declaration or a choice of cluster scheduling | Placement, wiring, readiness and any data move |
| Move a service to another machine or vendor | One change to its placement or implementation | Compatibility, identity, data transfer, interruption and recovery |
| Run a container or keep a program alive | The same declaration on macOS and Linux | The Mac guest, engine, operating-system supervisor, restart and expiry |
| Explore or develop against a real service | A sandbox command or fixture request | The shipping image, isolated data, address, lifetime and cleanup |
| Connect to a machine, app or database | Its logical address | Lookup, transport, interactive terminal, logs and exit status |
| Deliver and observe a change | A merge | Build, deployment, drain, recovery, drift detection, telemetry, dashboards and alerts |
| Receive an event or send mail | A request naming its supplier, subscribers or domain | Protocol handling, delivery, retries, duplicate suppression, DNS and delivery evidence |
| Add a region | One environment or regional placement | Routing, data residency, replication and failure isolation |
| Change declaration language | The same domain values in the new language | Equivalent effects, diagnostics, worker semantics and distribution |

An app describes its needs. A machine supplies capacity. An instance supplies a service. An environment relates them. A daemon is supervised by the operating system. A worker consumes work inside an application. An unlisted service can first run as a container or composition. A gap in a managed implementation belongs to the engine. It does not become a second configuration language for users.

## Release scope

All ten companies below must fit. Internal milestones are increments toward this release. A missing category is product work even when the first team to use Zirbana can live without it.

| Company | What would expose a gap |
| --- | --- |
| Marketplace | Correlate seller payouts and duplicate payment events while serving live updates. |
| Tenant SaaS | Add SSO, SCIM and an audit trail, then keep tenant data in its assigned region behind one name. |
| AI product | Combine retrieval, vector search, model routing, GPU capacity and isolated execution. |
| Ledger | Reconcile idempotent writes, transactional outbox delivery and partner mTLS across isolated cells. |
| Device fleet | Connect devices over MQTT with individual identities, ingest telemetry and roll out updates. |
| Media pipeline | Upload objects, transcode on worker pools, deliver signed playback and account for cost. |
| Analytics | Buffer high-volume ingestion, query a columnar store and export a consistent result. |
| Mobile backend | Manage uploads, abuse limits and push fan-out through APNs and FCM. |
| Shop | Hold inventory through a traffic spike, handle payment retries and send receipts once. |
| Developer platform | Issue customer keys, meter usage, enforce per-customer limits and deliver signed webhooks. |

Every company also needs builds, deployment, DNS and certificates, private connectivity and egress, identity, observation, recovery and operator access. These are product responsibilities. New categories use the same lifecycle and one researched public interface. The first release covers developer machines running macOS on Apple silicon or Linux and deployments on owned or rented Linux machines. Docker and BuildKit run the workloads. A Mac uses a managed Linux guest. Cluster scheduling uses K3s. Apps can come from Node, Python, .NET or Rust source, files or an existing image. The worker also serves programs that run independently of a Zirbana deployment.

The product owns its integrations with code hosts, clouds and service providers. It does not host customers' infrastructure, define their application framework, require one company's build tools, or run workers as vendor functions. Windows and other container engines are outside this release.

## Version policy

The installed catalog fixes what a bare request resolves to. Its contents move forward with Zirbana, including prereleases. Resolution never asks a registry what happens to be newest at that moment. A deployment records the actual artifact identity. Upgrading a stateful service across a storage format boundary requires a supported conversion, the necessary source and destination programs and a recoverable cutover. An explicit major controls a major upgrade. A rebuild of the engine alone never authorizes reinitializing existing data.
