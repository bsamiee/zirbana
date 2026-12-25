# [BRIEF]

Zirbana (زیربنا, infrastructure) lets a team describe its company's backend in its own programming language. One Rust engine runs that backend on a laptop and deploys it to the company's machines and accounts. A team can also use one library of the engine alone, to deliver receipts from a worker or to install a service under `systemd` or `launchd`.

This brief states what Zirbana is for, built or not. [Interface](SHAPE.md) shows what works, and [Roadmap](ROADMAP.md) what is missing.

## [01]-[PRODUCT]

Developers ask for a database under a key of their app. The engine creates it with a role of its own and gives the app a typed connection. Operators choose where it runs and where its backups go. These principles decide every design:
- App requests name no account, machine, address, credential or release strategy
- Teams choose compute, data, DNS, ingress, secrets, state, backups, builds and observation independently of one another
- Resources start isolated. Sharing an instance, a quota or a failure domain is declared, with who shares it
- Each service has a self-hosted choice, and hosted choices from more than one supplier wherever its interface permits
- Local services need no Zirbana account. Calls to outside services use the team's own accounts
- Plans show the effect of a change on data, availability, access and spend before the operation that commits it
- Renaming keeps a resource. Reading an existing one, taking over its management and creating one are different requests
- Data stays when its declaration disappears. Deleting it takes an explicit selection
- Interrupted requests are recovered. When the supplier cannot tell the outcome, the engine says that it is unknown
- Unsupported properties, missing prices and unread resources are reported as such
- Tools and supplier APIs are current. The engine, language packages, protocols and runtime images can be reproduced

## [02]-[REPLACEMENT]

Judge a replacement by the work a team no longer does by hand. Zirbana uses existing database engines, libraries and protocols, and replaces the tools that operate them.

| [INDEX] | [WORK]           | [REFERENCE]                                  | [GOAL]                                                           |
| :-----: | :--------------- | :------------------------------------------- | :--------------------------------------------------------------- |
|  [01]   | Infrastructure   | Terraform, OpenTofu, Pulumi, Alchemy         | Discover, import, plan, change and retire native resources       |
|  [02]   | App composition  | Aspire, SST, Encore                          | Run the app with its actual dependencies and typed access        |
|  [03]   | Deployment       | Compose, Kamal, Coolify, Dokku               | Build once, deliver, switch traffic, drain and recover a release |
|  [04]   | Host services    | `systemd`, `launchd`                         | Install and supervise a program or timer from one declaration    |
|  [05]   | Database changes | Atlas, Alembic                               | Bring a live database to its declared schema and data            |
|  [06]   | Background work  | Durable execution systems                    | Commit work with app data and resume after interruption          |
|  [07]   | Operations       | Provider consoles, collectors and dashboards | Observe, diagnose and act through the same addresses             |

Teams keep the definition in version control. Zirbana derives supplier calls, runtime configuration and release actions from it.

## [03]-[COMPANIES]

Ten companies test the product. One is supported when its team can develop, deploy, operate and recover everything in its row.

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

Developers work on Linux or an Apple silicon Mac. Docker runs their containers directly on Linux, and in a Linux virtual machine on a Mac. Deployments go to Linux machines and hosted services in accounts the team owns. Windows, another local container engine and an application framework are outside the product.

Definitions are written in TypeScript or Python. TypeScript, Python, C# and Rust code gets generated connections, runs queue workers and calls the engine. Tests in TypeScript, Python and C# start databases of their own. Any other program reads its connections from environment variables.

Support for a category of resources is complete when a team can create, change, observe, move, recover and remove them, and the documents say where the guarantees of suppliers differ.

## [05]-[NOT_BUILT]

- [Moves](design/backup-and-movement.md) to another supplier copy, catch up and switch writers within a stated data loss, as the app must not change
- Kubernetes clusters become a target beside machines, for teams that have one. The same app requests apply
- C# and Rust definitions write the same document as TypeScript and Python, so that one engine serves all four
- Supplier resources outside the service catalog get the same lifecycle, so that no second tool has to manage them
