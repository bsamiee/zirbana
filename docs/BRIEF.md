# [BRIEF]

Zirbana (زیربنا, infrastructure) lets a team describe a company's backend in its own programming language. One Rust engine runs the system from a laptop, a deployment job or the company's machines. A team can use one package on its own, from a worker that delivers receipts to a service managed by systemd or launchd.

## [01]-[PRODUCT]

Developers request a database by app key. The engine creates it with an application role and a typed connection. A production operator chooses where to run it, who can connect, when to back it up and how much data a recovery can lose. Moving to a hosted service changes placement. The engine plans the copy, catch-up and switch, or names the guarantee the destination cannot meet.

[Consumer contract](SHAPE.md) separates working interfaces from planned ones. [Roadmap](ROADMAP.md) names the work to reach the full product.

- Keep app requests independent of accounts, machines, addresses, credentials and release strategy
- Choose compute, data, DNS, ingress, secrets, state, backups, builds and observation independently
- Start with isolated resources. Share an instance, a quota or a failure domain by declaring who shares it
- Give each service a self-hosted choice and hosted choices across providers wherever the interface permits
- Let developers run local services without a Zirbana account. Calls to outside services use the team's accounts
- Show the effect of a change on data, availability, access and spend before the operation that commits it
- Preserve a resource through a rename. Distinguish reading an existing resource, taking over its management and creating one
- Retain data when a declaration disappears. Require an explicit selection to dispose of retained data
- Recover a recorded request after interruption. Surface an unknown outcome when the supplier cannot establish it
- Report unsupported properties, missing prices and unobserved resources as such
- Support current tools and provider APIs. Keep the installed engine, language packages, protocols and runtime images reproducible

## [02]-[REPLACEMENT]

Judge a replacement by the work a team can stop doing by hand. Native engines, libraries and protocols remain part of the implementation.

| [INDEX] | [WORK]           | [REFERENCE]                                  | [OUTCOME]                                                        |
| :-----: | :--------------- | :------------------------------------------- | :--------------------------------------------------------------- |
|  [01]   | Infrastructure   | Terraform, OpenTofu, Pulumi, Alchemy         | Discover, import, plan, change and retire native resources       |
|  [02]   | App composition  | Aspire, SST, Encore                          | Run the app with its actual dependencies and typed access        |
|  [03]   | Deployment       | Compose, Kamal, Coolify, Dokku               | Build once, deliver, switch traffic, drain and recover a release |
|  [04]   | Host services    | `systemd`, `launchd`                         | Install and supervise a program or timer from one declaration    |
|  [05]   | Database changes | Atlas, Alembic                               | Reconcile desired schema and data changes against a live catalog |
|  [06]   | Background work  | Durable execution systems                    | Commit work with app data and resume after interruption          |
|  [07]   | Operations       | Provider consoles, collectors and dashboards | Observe, diagnose and act through the same addresses             |

Teams keep the definition in version control. Zirbana derives provider calls, runtime configuration and release actions. A consumer can use a native resource outside the service catalog when the provider exposes enough information to manage its lifecycle.

## [03]-[COMPANIES]

Supporting all ten companies requires local development, delivery, operation and recovery in each case.

| [INDEX] | [COMPANY]          | [REQUIRED_WORK]                                                                   |
| :-----: | :----------------- | :-------------------------------------------------------------------------------- |
|  [01]   | Marketplace        | Seller payouts, payment events and live WebSocket sessions                        |
|  [02]   | Tenant SaaS        | SSO, SCIM, audit and regional data behind one name                                |
|  [03]   | AI product         | Vector search, model routing, GPUs and isolated execution of untrusted code       |
|  [04]   | Ledger             | Transactional outbox, point-in-time recovery, partner mTLS and isolated cells     |
|  [05]   | Device fleet       | MQTT, device certificates, telemetry ingestion and staged updates                 |
|  [06]   | Media pipeline     | Uploads, GPU workers, signed playback and cost per rendition                      |
|  [07]   | Analytics          | High-volume ingestion, columnar storage and consistent exports                    |
|  [08]   | Mobile backend     | Uploads, abuse limits and push delivery through APNs and FCM                      |
|  [09]   | Shop               | Traffic spikes, inventory holds, payment retries and duplicate receipt prevention |
|  [10]   | Developer platform | API keys, metering, per-customer limits and signed webhooks                       |

## [04]-[SCOPE]

Developers use Linux or Apple silicon Macs. Docker runs containers directly on Linux and through a Linux guest on macOS. Deployments target Linux machines, clusters and hosted services. Teams own their systems. Windows, another local container engine and an application framework fall outside the product.

TypeScript, Python, C# and Rust are the target languages for definitions, app access, workers, fixtures and automation. Any process can read connection values through its environment. A category is complete when a team can create, change, observe, move, recover and remove its resources, with documented differences in guarantees between suppliers.
