# [CAPABILITY_MATRIX]

Resource kinds Zirbana manages, reached on 2026-11-29 by crossing each first-year need of the ten companies of `docs/BRIEF.md` with its scope categories and the requests of `docs/SHAPE.md`. Sections 02 to 13 hold one row per kind, an area of BRIEF's category table each, and section 14 holds one row per kind and vendor, its vendor columns open for each vendor's read.

## [01]-[READING]

Companies take BRIEF's numbering: 1 marketplace, 2 tenant SaaS, 3 AI product, 4 ledger, 5 device fleet, 6 media pipeline, 7 analytics product, 8 mobile backend, 9 shop, 10 developer platform.

Machine modules are `digitalocean`, `aws`, `azure`, `google`, and `incus`.

Columns of each area table:
- `[REQUEST]`: SHAPE or DESIGN value asking for the kind, `Derived` where the engine derives it from other values, `None` where SHAPE holds no value
- `[COMPANIES]`: companies meeting the kind in their first year or by their BRIEF row, `by year 2` where their growth alone names it, `None named` where no company names it
- `[SELF_HOSTED]`: catalog member or engine form serving the kind on machines
- `[HOSTED]`: vendor forms, a backticked builder where the definition holds one, a plain name for a vendor companies run with no builder
- `None` in `[HOSTED]`: no vendor form, followed by the kind's no-vendor form
- `[OPERATIONS]`: operation sets below, with `Unstated` where no form exists to act on

First-year marks are research judgments drawn from each company's own engineering write-ups, and a mark with no write-up behind it is a judgment alone.

Operation sets:

| [INDEX] | [SET]      | [ACTS]                                                                           |
| :-----: | :--------- | :------------------------------------------------------------------------------- |
|  [01]   | Lifecycle  | `Read`, `Create`, `Update`, `Delete`, `Import` of an object with native identity |
|  [02]   | Replace    | `Create`, `Gate`, `Cutover`, `Delete` of old identity, for a create-only field   |
|  [03]   | Share      | Observe, create, and retire inside a running server                              |
|  [04]   | Move       | `Create` target, `Copy`, `Verify`, `Fence`, `Cutover`, `Delete`                  |
|  [05]   | Read alone | `Read` of an object a person made, never created or deleted                      |
|  [06]   | Bootstrap  | Account and credential check, state bucket, secret read before any plan          |
|  [07]   | Render     | Files and units the engine writes and registers on a host or cluster             |
|  [08]   | Runtime    | Calls of the relay or worker library outside every plan                          |

## [02]-[COMPUTE]

Requests:

| [INDEX] | [KIND]          | [REQUEST]                                          | [COMPANIES]               | [OPERATIONS]                          |
| :-----: | :-------------- | :------------------------------------------------- | :------------------------ | :------------------------------------ |
|  [01]   | Rented machine  | `machine(name, <vendor>.server({ size, region }))` | 1 to 10                   | Lifecycle, Replace                    |
|  [02]   | Access key      | Derived per machine                                | 1 to 10                   | Lifecycle                             |
|  [03]   | Firewall        | Derived: 22, 443, each `{ tcp }` route port        | 1 to 10                   | Lifecycle                             |
|  [04]   | Volume          | Derived per stateful instance                      | 1 to 10                   | Lifecycle, Move                       |
|  [05]   | Movable address | Derived where its vendor holds one                 | 1 to 10                   | Lifecycle                             |
|  [06]   | Baseline        | Derived per machine                                | 1 to 10                   | Render                                |
|  [07]   | Container       | `container(name, {...})`                           | 1 to 10                   | Lifecycle, Replace                    |
|  [08]   | App process     | `processes` of `app(...)`                          | 1 to 10                   | Replace by release steps              |
|  [09]   | Daemon          | `daemon(name, {...})`, `github.runner()`           | 1 to 10 by `tend`         | Render                                |
|  [10]   | Cluster         | `scheduling: 'cluster'`                            | 7, with 1 and 5 by year 2 | Render, Move                          |
|  [11]   | GPU             | `gpus` of a process, GPU size of a machine         | 3, 6                      | `Read` of capacity, machine Lifecycle |
|  [12]   | Sandbox         | `zirbana sandbox`, `sandbox(...)`                  | 3                         | Lifecycle, `Delete` at expiry         |

Forms:

| [INDEX] | [KIND]          | [SELF_HOSTED]                                            | [HOSTED]                                               |
| :-----: | :-------------- | :------------------------------------------------------- | :----------------------------------------------------- |
|  [01]   | Rented machine  | Owned machine, `ssh({ host, user })`                     | `<vendor>.server` of each machine module               |
|  [02]   | Access key      | Key in secret store, written by baseline                 | Vendor key object, else a field of its machine         |
|  [03]   | Firewall        | None stated for an owned machine                         | Firewall of each machine vendor                        |
|  [04]   | Volume          | Project of its machine's store filesystem                | Block volume of each machine vendor                    |
|  [05]   | Movable address | None: records leave a dead machine                       | DigitalOcean reserved IP, each vendor's static address |
|  [06]   | Baseline        | Docker or K3s, `tailscaled`, `tend`, owned-file register | None: host files and units                             |
|  [07]   | Container       | Docker Engine, workload under K3s                        | None: Docker or K3s alone                              |
|  [08]   | App process     | Built image as container or Deployment                   | None: a worker as a vendor's function is outside       |
|  [09]   | Daemon          | Unit of launchd or systemd                               | None: a host's supervisor alone                        |
|  [10]   | Cluster         | K3s over its environment's machines                      | None stated, companies run EKS and GKE                 |
|  [11]   | GPU             | NVIDIA container toolkit, CDI devices                    | GPU sizes of each machine vendor                       |
|  [12]   | Sandbox         | Expiring container on this computer or a machine         | None: container with a lifetime                        |

## [03]-[STORES]

Requests:

| [INDEX] | [KIND]              | [REQUEST]                                 | [COMPANIES]                | [OPERATIONS]                 |
| :-----: | :------------------ | :---------------------------------------- | :------------------------- | :--------------------------- |
|  [01]   | Relational server   | Derived `main`, `instance(postgres, ...)` | 1 to 10                    | Lifecycle, `Gate`, Move      |
|  [02]   | Database share      | `postgres({ extensions, structure })`     | 1 to 10                    | Share                        |
|  [03]   | Embedded database   | None                                      | 8 by year 2                | Render of volume and backup  |
|  [04]   | Cache               | `cache()`                                 | All but 4                  | Lifecycle, Share of a prefix |
|  [05]   | Kept key-value      | `kv()`                                    | 3, 4, 5, 9                 | Lifecycle                    |
|  [06]   | Queue               | `queue()`, `receive(queue)`               | 1 to 10                    | Share                        |
|  [07]   | Stream              | `stream({ retention })`                   | 5, 7                       | Share                        |
|  [08]   | Object storage      | Derived from `forms`                      | 1 to 10                    | Lifecycle                    |
|  [09]   | Bucket and key      | `bucket({ public, expire, lock })`        | 1 to 10                    | Lifecycle, Share of a key    |
|  [10]   | State bucket        | Derived `<backend>-state`                 | 1 to 10                    | Bootstrap                    |
|  [11]   | Analytical database | `clickhouse({ structure, streams })`      | 4, 7, 10, with 6 by year 2 | Lifecycle, Share             |
|  [12]   | Vector index        | `extensions: ['vector']` of `postgres()`  | 3                          | Share                        |
|  [13]   | Time series         | None                                      | 5                          | Unstated                     |
|  [14]   | Search index        | None                                      | 1, 2, 3, 9                 | Share                        |

Forms:

| [INDEX] | [KIND]              | [SELF_HOSTED]                                             | [HOSTED]                                               |
| :-----: | :------------------ | :-------------------------------------------------------- | :----------------------------------------------------- |
|  [01]   | Relational server   | PostgreSQL with PgBouncer, CloudNativePG under K3s        | `neon.postgres()`, companies run Supabase and RDS      |
|  [02]   | Database share      | Database and roles on its server                          | Database and role in a Neon project                    |
|  [03]   | Embedded database   | SQLite or DuckDB, a file on a volume                      | None: library inside its app                           |
|  [04]   | Cache               | Valkey, one server every app's cache shares               | `aiven.cache()`, companies run ElastiCache and Upstash |
|  [05]   | Kept key-value      | Valkey server per request, never evicting                 | None: refused by name with its vendor facts            |
|  [06]   | Queue               | Work schema in its receiver's PostgreSQL database         | None of its own: relational form                       |
|  [07]   | Stream              | Work schema database on PostgreSQL                        | None of its own: relational form                       |
|  [08]   | Object storage      | SeaweedFS, RustFS under `members`                         | `cloudflare.r2()`, S3, Cloud Storage, Azure Blob       |
|  [09]   | Bucket and key      | Bucket and IAM key on SeaweedFS                           | Bucket and key at its object storage form              |
|  [10]   | State bucket        | Files under home with `local` alone                       | Bucket at its backend's object storage form            |
|  [11]   | Analytical database | ClickHouse server, database and user                      | ClickHouse Cloud                                       |
|  [12]   | Vector index        | Extension pgvector in PostgreSQL's image                  | Relational form, companies run turbopuffer             |
|  [13]   | Time series         | No member stated, TimescaleDB unverified on PostgreSQL 19 | Companies run Timescale Cloud                          |
|  [14]   | Search index        | `pg_textsearch` in PostgreSQL's image                     | Companies run Meilisearch, OpenSearch, Algolia         |

## [04]-[NETWORKING]

Region comes from BRIEF's scope list, which holds regions with routing and data residency, where its category table holds no region row.

Requests:

| [INDEX] | [KIND]             | [REQUEST]                                 | [COMPANIES]                      | [OPERATIONS]                      |
| :-----: | :----------------- | :---------------------------------------- | :------------------------------- | :-------------------------------- |
|  [01]   | DNS zone           | `zone: cloudflare.zone(domain)`           | 1 to 10                          | Read alone, `Import`              |
|  [02]   | DNS record         | Derived per route, mail domain, challenge | 1 to 10                          | Lifecycle                         |
|  [03]   | Certificate        | Derived per self-hosted host              | 1 to 10                          | `Create`, `Update` at renewal     |
|  [04]   | Edge host          | Derived per route                         | 1 to 10                          | Lifecycle, Move between forms     |
|  [05]   | Tunnel             | `forms: [cloudflare.tunnel()]`            | None named apart from edge       | Lifecycle                         |
|  [06]   | CDN cache          | Derived per tunnelled host                | 1 to 10, 6 on more CDNs than one | Lifecycle                         |
|  [07]   | Route              | `route(target, {...})`, derived           | 1 to 10                          | Render                            |
|  [08]   | Balancing          | `place(thing, { replicas })`              | 1 to 10                          | Render                            |
|  [09]   | Service address    | Process reference under `needs`           | 1 to 10                          | Render                            |
|  [10]   | Tailnet            | `network: tailscale.tailnet()`            | 1 to 10                          | Read alone                        |
|  [11]   | Tailnet key        | Derived per machine                       | 1 to 10                          | `Create`, `Delete`                |
|  [12]   | Tailnet policy     | Derived tags, grants, routes, SSH rules   | 1 to 10                          | `Read`, `Update` under `If-Match` |
|  [13]   | Client certificate | `route(target, { ca })`, `{ tcp }` port   | 4, 5                             | Render                            |
|  [14]   | Fixed egress       | None                                      | 1, 2, 3, 4, 6, 10                | Unstated                          |
|  [15]   | Region             | None: second environment or one value     | 2, 4, 7, and 7 of 10 by year 2   | Move                              |

Forms:

| [INDEX] | [KIND]             | [SELF_HOSTED]                                       | [HOSTED]                                           |
| :-----: | :----------------- | :-------------------------------------------------- | :------------------------------------------------- |
|  [01]   | DNS zone           | None: a zone sits at its vendor                     | `cloudflare.zone`                                  |
|  [02]   | DNS record         | None: records sit at their zone's vendor            | Record at its zone's vendor, owned by its comment  |
|  [03]   | Certificate        | Engine's ACME DNS-01 order, renewed by ARI          | Cloudflare's certificate under its tunnel          |
|  [04]   | Edge host          | Records per machine, Traefik on each                | `cloudflare.tunnel()`                              |
|  [05]   | Tunnel             | None: tailnet carries private traffic               | Cloudflare Tunnel, connector token, CNAME per host |
|  [06]   | CDN cache          | None: origin headers alone                          | Cloudflare Cache Rule, Bunny, Fastly               |
|  [07]   | Route              | Traefik router, Gateway API route under K3s         | Host at its edge form                              |
|  [08]   | Balancing          | Traefik on every machine over every replica         | Tunnel's nearest connector                         |
|  [09]   | Service address    | Container name, tailnet address, cluster Service    | None: an address inside its backend                |
|  [10]   | Tailnet            | None stated                                         | Tailnet its Tailscale credential owns              |
|  [11]   | Tailnet key        | None                                                | Tailscale auth key                                 |
|  [12]   | Tailnet policy     | None                                                | Fragment of Tailscale's policy file                |
|  [13]   | Client certificate | Traefik client certificate check, TCP router by SNI | None: Tunnel sends it to self-hosted edge          |
|  [14]   | Fixed egress       | NAT on a machine, by companies                      | Companies run vendor NAT                           |
|  [15]   | Region             | Environment per region                              | Regions of each machine vendor                     |

## [05]-[IDENTITY]

Requests:

| [INDEX] | [KIND]               | [REQUEST]                                     | [COMPANIES]                   | [OPERATIONS]                   |
| :-----: | :------------------- | :-------------------------------------------- | :---------------------------- | :----------------------------- |
|  [01]   | Directory            | Derived `identity-main`, `instance(identity)` | 1 to 10                       | Lifecycle, `Gate`              |
|  [02]   | Project and clients  | `identity({ callback, native })`              | 1 to 10                       | Share                          |
|  [03]   | Tenant SSO and SCIM  | `organizations` of its directory instance     | 2                             | Share                          |
|  [04]   | Authorization        | None beyond project roles                     | None named                    | Unstated                       |
|  [05]   | Secret store         | `forms: [doppler.project()]`, else derived    | 1 to 10                       | Bootstrap, Read alone          |
|  [06]   | Store token          | Derived per environment config                | 1 to 10                       | `Create`, `Delete`             |
|  [07]   | Generated credential | Derived per share                             | 1 to 10, rotation 3, 4, 5, 10 | Share, rotation unstated       |
|  [08]   | Vendor credential    | Derived per vendor module                     | 1 to 10                       | Bootstrap                      |
|  [09]   | Operator access      | `access: [grant(team, role)]`                 | 1 to 10                       | Read alone, `Update` of policy |
|  [10]   | Machine identity     | Derived host key, CI's workload identity      | 4, 5                          | `Create`, `Read`               |
|  [11]   | Device identity      | None                                          | 5                             | Unstated                       |
|  [12]   | Audit log            | None                                          | 1, 2, 4, 5, 10                | Unstated                       |
|  [13]   | GitHub App           | Derived at first apply                        | 1 to 10                       | `Create` by a person, `Read`   |

Forms:

| [INDEX] | [KIND]               | [SELF_HOSTED]                                    | [HOSTED]                                        |
| :-----: | :------------------- | :----------------------------------------------- | :---------------------------------------------- |
|  [01]   | Directory            | Zitadel                                          | None stated, companies run WorkOS, Clerk, Auth0 |
|  [02]   | Project and clients  | Zitadel project and OIDC clients                 | None stated                                     |
|  [03]   | Tenant SSO and SCIM  | Zitadel organizations and identity providers     | Companies run WorkOS                            |
|  [04]   | Authorization        | Zitadel roles, companies run OpenFGA and OPA     | None stated                                     |
|  [05]   | Secret store         | Age records in its state bucket                  | `doppler.project()`                             |
|  [06]   | Store token          | CI's age key as an Actions secret                | Doppler service token                           |
|  [07]   | Generated credential | Password per role or ACL user, rotation unstated | Vendor's own rotation                           |
|  [08]   | Vendor credential    | None                                             | Token under its vendor's own variable name      |
|  [09]   | Operator access      | Tailnet SSH rules, age recipients                | Repository people, Tailscale policy             |
|  [10]   | Machine identity     | Engine's Ed25519 host key, companies run SPIRE   | Tailscale workload identity federation          |
|  [11]   | Device identity      | No member stated, companies run step-ca          | None stated                                     |
|  [12]   | Audit log            | Engine's record of each act                      | None stated                                     |
|  [13]   | GitHub App           | None                                             | GitHub App by manifest flow, its key            |

## [06]-[OBSERVATION]

Requests:

| [INDEX] | [KIND]             | [REQUEST]                                     | [COMPANIES]                      | [OPERATIONS]      |
| :-----: | :----------------- | :-------------------------------------------- | :------------------------------- | :---------------- |
|  [01]   | Collector          | Derived per machine                           | 1 to 10                          | Lifecycle         |
|  [02]   | Telemetry instance | Derived, `place(telemetry, ...)`              | 1 to 10, traces 1 to 4, 7, 9, 10 | Lifecycle, Move   |
|  [03]   | Dashboard          | Derived per environment, app, member, machine | 1 to 10                          | Render, Lifecycle |
|  [04]   | Alert rule         | `alerts` of an app, derived                   | 1 to 10                          | Render, Lifecycle |
|  [05]   | Objective          | None                                          | 10                               | Unstated          |
|  [06]   | Uptime probe       | Derived per route                             | 1 to 10                          | Lifecycle         |
|  [07]   | Status page        | None                                          | 10                               | Unstated          |
|  [08]   | Error group        | Derived from OTLP exceptions                  | 1 to 10                          | Runtime           |
|  [09]   | Alert issue        | Derived per Alertmanager group                | 1 to 10                          | Runtime           |

Forms:

| [INDEX] | [KIND]             | [SELF_HOSTED]                                         | [HOSTED]                                    |
| :-----: | :----------------- | :---------------------------------------------------- | :------------------------------------------ |
|  [01]   | Collector          | `ocb` distribution, DaemonSet under K3s               | None: engine's own container                |
|  [02]   | Telemetry instance | Victoria stores, `vmalert`, Alertmanager              | `grafana.cloud()`                           |
|  [03]   | Dashboard          | Grafana provisioning files                            | Grafana Cloud dashboards over its API       |
|  [04]   | Alert rule         | `vmalert` rule file                                   | Grafana Cloud rule groups                   |
|  [05]   | Objective          | Burn-rate rules in `vmalert`                          | None stated                                 |
|  [06]   | Uptime probe       | Collector `http_check`, scheduled workflow job        | Cloudflare Worker, cron trigger, Workers KV |
|  [07]   | Status page        | No member stated                                      | Companies run Better Stack                  |
|  [08]   | Error group        | Collector `transform` and `count`, an issue per group | None: no Sentry protocol enters             |
|  [09]   | Alert issue        | Relay through its GitHub App                          | GitHub issues                               |

## [07]-[DELIVERY]

Requests:

| [INDEX] | [KIND]              | [REQUEST]                                   | [COMPANIES]       | [OPERATIONS]                           |
| :-----: | :------------------ | :------------------------------------------ | :---------------- | :------------------------------------- |
|  [01]   | Image build         | Source of an app                            | 1 to 10           | `Create`                               |
|  [02]   | Registry            | Derived per `scheduling`                    | 1 to 10           | `Read`                                 |
|  [03]   | Repository          | Derived from Git remote `origin`            | 1 to 10           | `Import`, `Read`, `Update`             |
|  [04]   | Actions secret      | Derived per environment                     | 1 to 10           | Lifecycle, write-only                  |
|  [05]   | Workflow file       | `zirbana generate`                          | 1 to 10           | Render                                 |
|  [06]   | Runner              | `github.runner()`                           | None named        | `Create`                               |
|  [07]   | Release             | Merge                                       | 1 to 10           | `Create`, `Gate`, `Cutover`            |
|  [08]   | Rollback            | `zirbana rollback`                          | 1 to 10           | `Cutover`                              |
|  [09]   | Preview             | `each: 'pull-request'`                      | 2, 9, 10          | Lifecycle, `Delete` at close or expiry |
|  [10]   | Structure migration | `structure` of `postgres()`, `clickhouse()` | 1 to 10           | `Update` with hazard kinds             |
|  [11]   | Drift               | Daily `maintain` job                        | None named        | `Read`                                 |
|  [12]   | Cost                | None, `plan` prints it                      | 3, 5, 6, 7, 8, 10 | `Read`                                 |
|  [13]   | Feature flag        | `flags()` with `set` rows                   | 1, 2, 3, 4, 5, 8  | Render                                 |

Forms:

| [INDEX] | [KIND]              | [SELF_HOSTED]                                | [HOSTED]                                          |
| :-----: | :------------------ | :------------------------------------------- | :------------------------------------------------ |
|  [01]   | Image build         | BuildKit on its building daemon              | None stated, companies run Depot and Blacksmith   |
|  [02]   | Registry            | Deployer's registry over SSH, K3s's registry | Pulls from GHCR, `registry.digitalocean.com`, ECR |
|  [03]   | Repository          | None                                         | GitHub repository, imported                       |
|  [04]   | Actions secret      | None                                         | GitHub Actions secret                             |
|  [05]   | Workflow file       | Committed file and `actions.lock`            | None: file in its repository                      |
|  [06]   | Runner              | Daemon on a machine                          | GitHub registration token                         |
|  [07]   | Release             | Release manifest and operation in its store  | None: engine's own steps                          |
|  [08]   | Rollback            | Kept manifests and image archives            | None: engine's own steps                          |
|  [09]   | Preview             | Copy on its environment's machines           | Companies run Neon branches                       |
|  [10]   | Structure migration | Diff tool against its server                 | Same diff against its hosted form                 |
|  [11]   | Drift               | `Read` of each kind                          | None: each kind's own read                        |
|  [12]   | Cost                | Modeled from dated prices                    | Vendor price APIs                                 |
|  [13]   | Feature flag        | OFREP served by flagd                        | Companies run LaunchDarkly                        |

## [08]-[BACKGROUND_WORK]

Queues and streams are store kinds, since each sits in a PostgreSQL database of its own or of its receiver.

Requests:

| [INDEX] | [KIND]        | [REQUEST]                              | [COMPANIES]          | [OPERATIONS] |
| :-----: | :------------ | :------------------------------------- | :------------------- | :----------- |
|  [01]   | Schedule      | `schedule(cron, { into })` of a worker | All but 6            | Runtime      |
|  [02]   | Durable steps | `ctx.step`, `ctx.sleep`, `ctx.wait`    | 1, 3, 4, 5, 6, 9, 10 | Runtime      |
|  [03]   | Mover         | Derived per transfer and retention     | 1 to 10              | Runtime      |

Forms:

| [INDEX] | [KIND]        | [SELF_HOSTED]                       | [HOSTED]                                                                       |
| :-----: | :------------ | :---------------------------------- | :----------------------------------------------------------------------------- |
|  [01]   | Schedule      | Worker library over its work schema | None: each slot enqueues into a queue                                          |
|  [02]   | Durable steps | Work schema in PostgreSQL           | None: companies run Temporal Cloud and Inngest, a vendor's function is outside |
|  [03]   | Mover         | Engine's mover between databases    | None: engine's own process                                                     |

## [09]-[DATA_MOVEMENT]

Requests:

| [INDEX] | [KIND]              | [REQUEST]                                        | [COMPANIES]          | [OPERATIONS]                          |
| :-----: | :------------------ | :----------------------------------------------- | :------------------- | :------------------------------------ |
|  [01]   | Backup bucket       | `backup` of `backblaze.b2` or `cloudflare.r2`    | 1 to 10              | Lifecycle                             |
|  [02]   | Backup              | Derived per stateful instance                    | 1 to 10              | `Create`, `Verify` by a tried restore |
|  [03]   | Restore to a time   | None: tried restores run daily, no restore act   | 1 to 10              | `Copy`, `Verify`                      |
|  [04]   | Major upgrade       | `major` of an instance                           | None named           | `Update` inside its `window`          |
|  [05]   | Move of stored data | Change of form, machine, or `scheduling`, `move` | 7 of 10 by year 2    | Move                                  |
|  [06]   | Data migration      | `once: 'release'`, `once: 'seed'`                | 3, 4, 6, 7, 8, 9, 10 | `Create`, `Gate`                      |
|  [07]   | Image archive       | Derived per release                              | 1 to 10              | `Create`, `Delete` past 5 releases    |

Forms:

| [INDEX] | [KIND]              | [SELF_HOSTED]                                      | [HOSTED]                                        |
| :-----: | :------------------ | :------------------------------------------------- | :---------------------------------------------- |
|  [01]   | Backup bucket       | First backup at its backend's object storage form  | `backblaze.b2(bucket)`, `cloudflare.r2(bucket)` |
|  [02]   | Backup              | Each member form's own backup, a path per instance | Vendor's own history at Neon and Aiven          |
|  [03]   | Restore to a time   | Each member form's own restore                     | Vendor recovery                                 |
|  [04]   | Major upgrade       | Conversion with each major's image, one-off job    | Majors its vendor serves                        |
|  [05]   | Move of stored data | Physical, logical, copy, or import method          | Between forms                                   |
|  [06]   | Data migration      | Container task per release, Job under K3s          | None: its app's own image                       |
|  [07]   | Image archive       | OCI layout in its backup bucket                    | Backup bucket's form                            |

## [10]-[HARDENING]

Requests:

| [INDEX] | [KIND]         | [REQUEST] | [COMPANIES] | [OPERATIONS] |
| :-----: | :------------- | :-------- | :---------- | :----------- |
|  [01]   | Route firewall | None      | 1           | Unstated     |
|  [02]   | Rate limit     | None      | 8, 10       | Unstated     |
|  [03]   | Ban decision   | None      | None named  | Unstated     |
|  [04]   | Image scan     | None      | None named  | Unstated     |

Forms:

| [INDEX] | [KIND]         | [SELF_HOSTED]                   | [HOSTED]                       |
| :-----: | :------------- | :------------------------------ | :----------------------------- |
|  [01]   | Route firewall | Coraza rules inside its proxy   | Companies run Cloudflare's WAF |
|  [02]   | Rate limit     | Proxy middleware over a counter | None stated                    |
|  [03]   | Ban decision   | CrowdSec decisions as data      | None stated                    |
|  [04]   | Image scan     | No member stated                | None stated                    |

## [11]-[INTEGRATIONS]

Requests:

| [INDEX] | [KIND]              | [REQUEST]                              | [COMPANIES]          | [OPERATIONS]                              |
| :-----: | :------------------ | :------------------------------------- | :------------------- | :---------------------------------------- |
|  [01]   | Relay               | Derived `relay-main` at `hooks.<zone>` | 1 to 10              | Lifecycle                                 |
|  [02]   | Inbound events      | `<vendor>.events([...], { connect })`  | 1, 2, 3, 4, 9, 10    | Lifecycle, Runtime                        |
|  [03]   | Outbound webhook    | None                                   | 2, 4, 5, 6, 7, 9, 10 | Unstated                                  |
|  [04]   | Mail domain         | `mail({ from, events })`, `forms`      | All but 6            | Lifecycle, records into its zone          |
|  [05]   | Mail key            | Derived per mail domain                | All but 6            | `Create`, `Delete`                        |
|  [06]   | Mail send           | Message on a `mail()` queue            | All but 6            | Runtime                                   |
|  [07]   | Push                | None                                   | 1, 4, 5, 8           | Runtime, Read alone of keys a person made |
|  [08]   | SMS                 | None                                   | Within 1, 4, 5, 8    | Unstated                                  |
|  [09]   | Payment events      | `stripe.events([...])`                 | 1, 2, 3, 4, 7, 9, 10 | Lifecycle, Runtime                        |
|  [10]   | Model call          | None                                   | 3                    | Unstated                                  |
|  [11]   | On-call destination | `oncall: [pagerduty.service(...)]`     | None named           | Lifecycle, Runtime                        |

Forms:

| [INDEX] | [KIND]              | [SELF_HOSTED]                              | [HOSTED]                                      |
| :-----: | :------------------ | :----------------------------------------- | :-------------------------------------------- |
|  [01]   | Relay               | Relay process and its database             | None: engine's own process                    |
|  [02]   | Inbound events      | Relay verifies and commits each event      | Webhook endpoint at each vendor               |
|  [03]   | Outbound webhook    | Relay signer over its work schema          | Companies run Svix and Hookdeck Outpost       |
|  [04]   | Mail domain         | Stalwart, Mailpit capturing                | Resend, companies run Postmark and SES        |
|  [05]   | Mail key            | None                                       | Resend key scoped to its domain               |
|  [06]   | Mail send           | Relay over SMTP to Stalwart                | Resend `POST /emails`                         |
|  [07]   | Push                | Companies run ntfy                         | APNs, FCM, companies run Expo                 |
|  [08]   | SMS                 | None stated                                | Companies run Twilio                          |
|  [09]   | Payment events      | None: payments exist at a vendor alone     | Stripe event destination, companies run Adyen |
|  [10]   | Model call          | Serving by vLLM or SGLang on a GPU machine | Model providers' APIs, OpenRouter             |
|  [11]   | On-call destination | Repository issue                           | PagerDuty service                             |

## [12]-[GATEWAYS]

Requests:

| [INDEX] | [KIND]            | [REQUEST]                                     | [COMPANIES] | [OPERATIONS] |
| :-----: | :---------------- | :-------------------------------------------- | :---------- | :----------- |
|  [01]   | API gateway       | None                                          | 10          | Unstated     |
|  [02]   | Inference gateway | None                                          | 3           | Unstated     |
|  [03]   | MQTT ingress      | Process `port: { tcp }`, `route(..., { ca })` | 5           | Render       |

Forms:

| [INDEX] | [KIND]            | [SELF_HOSTED]                                                     | [HOSTED]                            |
| :-----: | :---------------- | :---------------------------------------------------------------- | :---------------------------------- |
|  [01]   | API gateway       | Forward authentication at Traefik                                 | None stated                         |
|  [02]   | Inference gateway | Companies run LiteLLM and Agent Router                            | Companies run Cloudflare AI Gateway |
|  [03]   | MQTT ingress      | Broker as a container behind a TCP router, broker member unstated | Companies run vendor brokers        |

## [13]-[DATA_PIPELINES]

Requests:

| [INDEX] | [KIND]         | [REQUEST]                                       | [COMPANIES]          | [OPERATIONS]                 |
| :-----: | :------------- | :---------------------------------------------- | :------------------- | :--------------------------- |
|  [01]   | Standby        | `replicas` of a stateful instance's `place` row | 1, 2, 3, 4, 5, 8, 10 | Lifecycle, failover by lease |
|  [02]   | Change capture | None                                            | 3                    | Unstated                     |
|  [03]   | Export         | `streams` of `clickhouse()`, one case alone     | 1, 2, 4, 5, 7        | Runtime                      |

Forms:

| [INDEX] | [KIND]         | [SELF_HOSTED]                                          | [HOSTED]                       |
| :-----: | :------------- | :----------------------------------------------------- | :----------------------------- |
|  [01]   | Standby        | PostgreSQL streaming standbys, CloudNativePG under K3s | Vendor's own high availability |
|  [02]   | Change capture | Logical replication slot and publication               | Companies run ClickPipes       |
|  [03]   | Export         | Mover from a stream into ClickHouse                    | None stated                    |

## [14]-[VENDOR_ROWS]

One row per kind and vendor, where a builder names the vendor or a hosted form of that kind needs it; a vendor companies run with no builder takes a row once a builder enters.

Vendor columns each row takes beside `[OBJECT]`:

| [INDEX] | [COLUMN]          | [STATES]                                                              |
| :-----: | :---------------- | :-------------------------------------------------------------------- |
|  [01]   | `[OPERATION_IDS]` | Operations of its spec or SDK the kind calls                          |
|  [02]   | `[LIFECYCLE]`     | Vendor metadata or typed Rust stating create-only and computed fields |
|  [03]   | `[IDENTITY]`      | Native identity and its recoverable identifiers                       |
|  [04]   | `[MARK]`          | Tag, label, description, or comment holding ownership                 |
|  [05]   | `[IDEMPOTENCY]`   | Key its vendor takes, its scope, and its retention                    |
|  [06]   | `[SECRET_RETURN]` | Secret its vendor returns once, at create alone, or on read           |
|  [07]   | `[RECOVERY]`      | Evidence that finds an object after an ambiguous create               |
|  [08]   | `[ACCEPTANCE]`    | Live case proving create, `NoOp`, drift, replace, import, delete      |

### [14.1]-[COMPUTE_AND_NETWORK]

Azure and Google Cloud take a machine's access key inside their machine resource, as `osProfile` and `ssh-keys` metadata, so neither holds an access key row.

| [INDEX] | [KIND]           | [VENDOR]      | [OBJECT]                     |
| :-----: | :--------------- | :------------ | :--------------------------- |
|  [01]   | Rented machine   | DigitalOcean  | Droplet                      |
|  [02]   | Rented machine   | AWS           | EC2 instance                 |
|  [03]   | Rented machine   | Azure         | Virtual machine              |
|  [04]   | Rented machine   | Google Cloud  | Compute Engine instance      |
|  [05]   | Rented machine   | Incus         | Instance                     |
|  [06]   | Access key       | DigitalOcean  | SSH key                      |
|  [07]   | Access key       | AWS           | Key pair                     |
|  [08]   | Firewall         | DigitalOcean  | Firewall                     |
|  [09]   | Firewall         | AWS           | Security group               |
|  [10]   | Firewall         | Azure         | Network security group       |
|  [11]   | Firewall         | Google Cloud  | Firewall rule                |
|  [12]   | Volume           | DigitalOcean  | Volume                       |
|  [13]   | Volume           | AWS           | EBS volume                   |
|  [14]   | Volume           | Azure         | Managed disk                 |
|  [15]   | Volume           | Google Cloud  | Persistent disk              |
|  [16]   | Movable address  | DigitalOcean  | Reserved IP                  |
|  [17]   | Movable address  | AWS           | Elastic IP                   |
|  [18]   | Movable address  | Azure         | Public IP address            |
|  [19]   | Movable address  | Google Cloud  | Static external address      |
|  [20]   | DNS zone         | Cloudflare    | Zone                         |
|  [21]   | DNS record       | Cloudflare    | DNS record                   |
|  [22]   | Certificate      | Let's Encrypt | ACME order                   |
|  [23]   | Tunnel           | Cloudflare    | Tunnel and connector token   |
|  [24]   | CDN cache        | Cloudflare    | Cache Rule                   |
|  [25]   | CDN cache        | Bunny         | Pull zone                    |
|  [26]   | CDN cache        | Fastly        | Service                      |
|  [27]   | Tailnet          | Tailscale     | Tailnet                      |
|  [28]   | Tailnet key      | Tailscale     | Auth key                     |
|  [29]   | Tailnet policy   | Tailscale     | Policy file fragment         |
|  [30]   | Machine identity | Tailscale     | Workload identity credential |

### [14.2]-[STORES_AND_DATA]

Queues and streams take no row, since their hosted form is their relational form's.

| [INDEX] | [KIND]              | [VENDOR]         | [OBJECT]                      |
| :-----: | :------------------ | :--------------- | :---------------------------- |
|  [01]   | Relational server   | Neon             | Project                       |
|  [02]   | Database share      | Neon             | Database and role             |
|  [03]   | Preview             | Neon             | Branch                        |
|  [04]   | Cache               | Aiven            | Valkey service                |
|  [05]   | Object storage      | Cloudflare       | R2 bucket                     |
|  [06]   | Bucket and key      | Cloudflare       | R2 token                      |
|  [07]   | Object storage      | AWS              | S3 bucket                     |
|  [08]   | Bucket and key      | AWS              | IAM user and access key       |
|  [09]   | Object storage      | Google Cloud     | Cloud Storage bucket          |
|  [10]   | Bucket and key      | Google Cloud     | HMAC key                      |
|  [11]   | Object storage      | Azure            | Storage account and container |
|  [12]   | Backup bucket       | Backblaze        | B2 bucket                     |
|  [13]   | Backup bucket       | Backblaze        | Application key               |
|  [14]   | Analytical database | ClickHouse Cloud | Service                       |

### [14.3]-[IDENTITY_AND_DELIVERY]

| [INDEX] | [KIND]         | [VENDOR]     | [OBJECT]                |
| :-----: | :------------- | :----------- | :---------------------- |
|  [01]   | Secret store   | Doppler      | Project and config      |
|  [02]   | Store token    | Doppler      | Service token           |
|  [03]   | Repository     | GitHub       | Repository              |
|  [04]   | Actions secret | GitHub       | Actions secret          |
|  [05]   | GitHub App     | GitHub       | App and installation    |
|  [06]   | Runner         | GitHub       | Registration token      |
|  [07]   | Registry       | GitHub       | GHCR pull token         |
|  [08]   | Registry       | DigitalOcean | Container registry      |
|  [09]   | Registry       | AWS          | ECR authorization token |

### [14.4]-[OBSERVATION_AND_INTEGRATIONS]

| [INDEX] | [KIND]              | [VENDOR]        | [OBJECT]                           |
| :-----: | :------------------ | :-------------- | :--------------------------------- |
|  [01]   | Telemetry instance  | Grafana Cloud   | Stack and access policy token      |
|  [02]   | Dashboard           | Grafana Cloud   | Dashboard                          |
|  [03]   | Alert rule          | Grafana Cloud   | Rule group                         |
|  [04]   | Uptime probe        | Cloudflare      | Worker, cron trigger, KV namespace |
|  [05]   | Alert issue         | GitHub          | Issue                              |
|  [06]   | Payment events      | Stripe          | Event destination                  |
|  [07]   | Mail domain         | Resend          | Domain                             |
|  [08]   | Mail key            | Resend          | API key                            |
|  [09]   | Inbound events      | Resend          | Webhook                            |
|  [10]   | Mail send           | Resend          | Email                              |
|  [11]   | Push                | APNs            | Signing key a person made          |
|  [12]   | Push                | FCM             | Firebase project service account   |
|  [13]   | On-call destination | PagerDuty       | Service integration                |
|  [14]   | Model call          | Model providers | API key a person made              |

## [15]-[GAPS]

### [15.1]-[NO_VENDOR]

Kinds whose no-vendor form is their one form:
- Compute: baseline, container, app process, daemon, sandbox
- Stores: embedded database, kept key-value, and queue and stream, which take their relational form
- Networking: service address, client certificate route, and DNS zone and record, which take no self-hosted form
- Background work: schedule, durable steps, mover
- Delivery: workflow file, release, rollback, drift
- Data movement: data migration
- Observation: collector, error group
- Integrations: relay, and payment events, which take no self-hosted form

### [15.2]-[UNNAMED_CATEGORIES]

BRIEF categories no company names in its first year or its BRIEF row:
- Identity: authorization
- Hardening: intrusion detection and bans on machines, image scanning
- Data movement: major upgrades, since every company starts on a store's newest major
- Delivery: drift, and a self-hosted CI runner
- Networking: tunnels, whose one form serves the edge need of all ten
- Compute: daemons of a consumer's own, since `tend` alone serves all ten
- Integrations: notifications to an on-call destination

### [15.3]-[UNHELD_NEEDS]

Needs of a company that no BRIEF category holds:
- Long-lived websockets with their drain at a release (1, 2, 3, 5, 8), which a route reaches as any port, and Cloudflare ends at its server restarts
- Regions, data residency, and cells (2, 4, 7), held by BRIEF's scope list and absent from its category table
- SMS (within 1, 4, 5, 8), beside push in each company's account
- Metered usage of a developer platform's API (10)
- Signed playback of a media pipeline's renditions behind a CDN (6)
- Over-the-air updates of a device fleet (5)

### [15.4]-[NO_REQUEST]

Kinds BRIEF puts inside with no SHAPE value asking for them: embedded database, time series, search index, fixed egress, region, authorization, device identity, audit log, objective, status page, route firewall, rate limit, ban decision, image scan, outbound webhook, push, model call, API gateway, inference gateway, change capture, an export beyond a stream into ClickHouse, and a restore act. Members are unstated for time series, device identity, status page, image scan, and MQTT broker.

### [15.5]-[CONFLICTS]

- DESIGN holds search as no category, served by `pg_textsearch` inside PostgreSQL, where BRIEF puts search indexes inside as a store category
- Hetzner holds no row: the owner removed it on 2026-11-25, and SHAPE's machine modules are DigitalOcean, AWS, Azure, Google, and Incus
- Azure Blob's fit with a bucket's properties, which follow the S3 API, is owed by Azure's vendor read
