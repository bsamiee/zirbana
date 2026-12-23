# [BRIEF]

Zirbana (زیربنا, infrastructure) is one typed definition and one Rust engine for a company's whole backend: machines, networks, stores, apps, background work, delivery, identity, observation and the integrations between them.

## [01]-[PRODUCT]

Companies keep one definition in their own language in place of the tools they combine today:

| [INDEX] | [REPLACED]                               | [IN_THE_DEFINITION]                                                      |
| :-----: | :--------------------------------------- | :----------------------------------------------------------------------- |
|  [01]   | OpenTofu, Terraform, Pulumi, Alchemy     | Provider resources as values with plan, ownership, recovery and removal  |
|  [02]   | Aspire, SST, Encore                      | Apps and what they use, run on a laptop and deployed from the same lines |
|  [03]   | Kamal, Coolify, Dokku, Compose files     | Containers, releases, traffic switch, drain and rollback                 |
|  [04]   | systemd units and launchd property lists | One daemon value for both supervisors                                    |
|  [05]   | Atlas, Alembic, migration folders        | Desired database schema reconciled against the live catalog              |
|  [06]   | Vendor consoles                          | Values in code, reviewed and versioned                                   |
|  [07]   | Collector, dashboard and alert files     | Telemetry derived from what the definition declares                      |

Zirbana studies how those products work, rebuilds the best mechanism of each and runs none of their code. Runtimes run as themselves: Docker Engine, BuildKit, K3s, PostgreSQL, systemd, launchd and each provider's API.

No product combines owned machines, managed providers, reconciled database schemas, typed access in four languages and recoverable operations. Every capability works from the installed engine with no hosted account.

## [02]-[PRINCIPLES]

- Apps say what they use and environments say who supplies it. No app names a provider, machine, address or credential
- Choosing one supplier never chooses another. DNS, state, backups, secrets, proxy, network and compute are separate choices
- Every category has a self-hosted implementation and hosted ones across the major providers, chosen by one value
- Bare requests are complete. `postgres()` is an isolated, running, backed-up database with credentials and a typed connection
- Sharing a server, limit or failure domain is written down. Separate requests stay separate
- Plans list every operation, its cause, interruption, data effect and cost. Applying a plan performs those operations and no others
- Removing a declaration never deletes data. Changes that can only lose data are refused
- Adding machines, a cluster, a region or a hosted service changes the environment and no app line
- Numbers a user can want to change are fields with a stated default. Others come from the protocol, the provider or the target
- Resources outside the catalog are declared through the provider's own schema with the same plan, ownership and recovery
- Installed releases fix every version, prereleases included. Nothing supports a release older than the newest

## [03]-[OUTCOMES]

| [INDEX] | [TEAM_WANTS]                              | [TEAM_WRITES]                                  |
| :-----: | :---------------------------------------- | :--------------------------------------------- |
|  [01]   | Add an app, or reach another one          | One value                                      |
|  [02]   | Add a machine                             | One line                                       |
|  [03]   | Move a database to a provider or machine  | One value. Plans show the transfer and cutover |
|  [04]   | Give production another size or account   | One environment value                          |
|  [05]   | Grow to a cluster or a second region      | One environment value                          |
|  [06]   | Take over existing infrastructure         | An account name. Zirbana writes the definition |
|  [07]   | Rename or reorganize                      | One alias. Identity and data stay              |
|  [08]   | Develop against real services             | One command                                    |
|  [09]   | Test against a real service               | One line in the test                           |
|  [10]   | Deliver a change                          | One merge                                      |
|  [11]   | Release gradually, return to a release    | A strategy. One command                        |
|  [12]   | Know what a change costs                  | Nothing. Plans hold it                         |
|  [13]   | Observe the system and hear about failure | Nothing. Destinations for alerts               |
|  [14]   | Send mail, receive a payment event        | One request naming its domain or its events    |
|  [15]   | Reach a machine, database or process      | Its name                                       |
|  [16]   | Keep the system correct unattended        | Nothing. A controller runs on the environment  |

## [04]-[COMPANIES]

Ten companies built from nothing judge every design. Designs that make one of them write a second tool's file, open a vendor console or edit an app to grow are wrong.

| [INDEX] | [COMPANY]          | [NEEDS_BEYOND_APPS_AND_A_DATABASE]                                   |
| :-----: | :----------------- | :------------------------------------------------------------------- |
|  [01]   | Marketplace        | Seller payouts, payment events, live websocket service               |
|  [02]   | Tenant SaaS        | SSO, SCIM, audit log, data residency behind one name                 |
|  [03]   | AI product         | Vector search, model routing, GPUs, sandboxes for untrusted code     |
|  [04]   | Ledger             | Transactional outbox, point-in-time recovery, partner mTLS, cells    |
|  [05]   | Device fleet       | MQTT, device certificates, telemetry ingestion, staged updates       |
|  [06]   | Media pipeline     | Uploads, GPU worker pools, signed playback, cost per rendition       |
|  [07]   | Analytics          | High-volume ingestion, columnar store, consistent exports            |
|  [08]   | Mobile backend     | Uploads, abuse limits, APNs and FCM fan-out                          |
|  [09]   | Shop               | Traffic spikes, inventory holds, payment retries, receipts sent once |
|  [10]   | Developer platform | API keys, metering, per-customer limits, signed webhooks             |

## [05]-[SCOPE]

- Compute: machines, containers, apps, daemons, GPUs, sandboxes, K3s and hosted clusters, autoscaling
- Data: relational, cache, durable key-value, object, analytical, search, vector, time series, embedded files, change capture
- Work: queues, streams, schedules, durable workflows, message brokers
- Networking: DNS, certificates, routes, load balancing, private networks, mesh, firewalls, NAT, CDN, tunnels, fixed egress
- Security: identity, authorization, secrets and rotation, operator access, audit, API keys, rate limits, WAF, image scanning
- Delivery: builds, registries, releases, promotion, previews, drift, cost, policy, feature flags
- Observability: metrics, logs, traces, errors, dashboards, objectives, alerts, uptime
- Communication: webhooks in and out, mail, SMS, push, payment events, model routing, device messaging
- Continuity: backup, tested restore, point-in-time recovery, replication, failover, major upgrades, moves between suppliers
- Languages: definitions, app access, fixtures and workers in TypeScript, Python, C# and Rust

Developers use macOS on Apple silicon or Linux. Deployments run on Linux machines, clusters and providers. Windows, a second container engine, an app framework and hosting customers' systems are outside.

Categories are finished when one self-hosted and at least two hosted implementations can be created, changed, observed, moved, recovered and removed from one definition.
