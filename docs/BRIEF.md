# [BRIEF]

Zirbana (زیربنا, infrastructure) lets teams define a company's whole backend once in typed code. One Rust engine resolves that definition for each environment. It runs apps with real services on a developer's computer and deploys them to the team's machines and accounts.

Every [Rust library](ARCHITECTURE.md#04-libraries) must work on its own. Programs can [publish DNS records](../crates/networking/dns/README.md) or [run queue workers](../crates/messaging/jobs/README.md) without declaring a backend.

Product goals extend beyond current support. [Interface](SHAPE.md) describes available operations and [Roadmap](ROADMAP.md) identifies remaining work.

## [01]-[PRODUCT]

Apps request PostgreSQL under a key like `db`. Zirbana supplies a database, logins and typed connection settings for the app's driver. Moving from one machine to a cluster, adding a region or choosing a hosted database must leave app code and its request unchanged.

- Apps name what they need. Environments choose suppliers, accounts, machines, addresses, credentials, scale, exposure and release strategy
- Teams choose compute, storage, networking, DNS, ingress, builds, delivery, secrets, state, backups and telemetry independently
- Resources start isolated. Declarations name who shares a service instance, quota or failure domain
- Each service must offer a self-hosted choice and, where its contract permits, hosted choices from more than one supplier
- Suppliers preserve the requested protocol and behavior. Plans name prerequisites and unsupported choices before any purchase or data change
- Plans explain each change and its effects on data, availability, access and cost. They identify unread resources and missing prices
- Reading an existing object, adopting it and creating one are distinct choices. Renames preserve identity
- Removing a declaration retains its data. Deletion requires an explicit selection
- Interrupted work resumes from recorded results and live observations. An unconfirmed effect stays unresolved when repeating it risks duplication
- Teams can operate unattended on their own machines and learn of failures while every client is offline

## [02]-[REPLACEMENT]

Teams must be able to replace separate configuration files, scripts and console steps with one definition. Zirbana calls native APIs and protocols directly. Apps keep their own clients.

| [INDEX] | [WORK]           | [REFERENCE]                               | [GOAL]                                                     |
| :-----: | :--------------- | :---------------------------------------- | :--------------------------------------------------------- |
|  [01]   | Infrastructure   | Terraform, OpenTofu, Pulumi, Alchemy      | Discover, import, adopt, plan, change and retire resources |
|  [02]   | App composition  | Aspire, SST, Encore                       | Run apps with real dependencies and typed access           |
|  [03]   | Deployment       | Docker Compose, Kamal, Coolify, Dokku     | Build once, deliver, switch traffic, drain and roll back   |
|  [04]   | Host services    | `systemd` units, `launchd` property lists | Install and supervise programs and timers                  |
|  [05]   | Database changes | Atlas, Alembic                            | Reconcile live databases to declared schemas and data      |
|  [06]   | Background work  | Temporal, DBOS                            | Commit work with app data and resume after interruption    |
|  [07]   | Operations       | Provider consoles, Prometheus, Grafana    | Observe, alert, diagnose and act by resource address       |

## [03]-[COMPANIES]

Each company must be able to develop, deploy, operate and recover its entire workload from one definition.

| [INDEX] | [COMPANY]          | [REQUIRED_WORK]                                                                   |
| :-----: | :----------------- | :-------------------------------------------------------------------------------- |
|  [01]   | Marketplace        | Seller payouts, payment events and live WebSocket sessions                        |
|  [02]   | Tenant SaaS        | SSO, SCIM, audit history and data residency behind one name                       |
|  [03]   | AI product         | Vector search, model routing, GPUs and isolated execution of untrusted code       |
|  [04]   | Ledger             | Transactional outbox, point-in-time recovery, partner mTLS and isolated cells     |
|  [05]   | Device fleet       | MQTT, device certificates, telemetry ingestion and staged updates                 |
|  [06]   | Media pipeline     | Uploads, GPU workers, signed playback and cost per rendition                      |
|  [07]   | Analytics          | High-volume ingestion, columnar storage and consistent exports                    |
|  [08]   | Mobile backend     | Uploads, abuse limits and push delivery through APNs and FCM                      |
|  [09]   | Shop               | Traffic spikes, inventory holds, payment retries and duplicate receipt prevention |
|  [10]   | Developer platform | API keys, metering, per-customer limits and signed webhooks                       |

## [04]-[SCOPE]

Developers use Docker on Linux or in a Linux virtual machine on an Apple silicon Mac. Deployment targets include Linux machines, clusters and hosted services in accounts the team owns. Windows and alternative local container engines are outside scope.

Teams supply their application code and framework. The goal is to support TypeScript, Python, C# and Rust for definitions, app access, workers, fixtures and automation. The CLI currently evaluates [definitions](SHAPE.md#01-definition) in TypeScript, Python, C# and Rust. Rust programs can [deploy a document directly](ARCHITECTURE.md#012-definitions). Other programs read connection values from environment variables.

Developers and delivery runners must be able to [install private artifacts](../README.md#01-start) without a Zirbana checkout or public package release. Local work needs no Zirbana account. External services use the team's own accounts.

Tools and supplier APIs must stay current. Engine builds, SDKs, protocols and runtime images must be reproducible.

Support for a capability is complete when teams can create, change, observe, move, recover and remove its resources and know where supplier guarantees differ.
