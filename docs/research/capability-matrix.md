# [CAPABILITY_MATRIX]

Resource kinds Zirbana manages, reached on 2026-11-29 by crossing each first-year need of the ten companies of `docs/BRIEF.md` with its scope categories and the requests of `docs/SHAPE.md`. Sections 02 to 13 hold one row per kind, an area of BRIEF's category list each, its Regions area inside networking, and section 14 holds one row per kind and vendor, its vendor columns open for each vendor's read.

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
|  [03]   | Firewall        | Derived: 22 until joined, 443, `{ tcp }` ports     | 1 to 10                   | Lifecycle                             |
|  [04]   | Volume          | Derived per rented machine                         | 1 to 10                   | Lifecycle, Move                       |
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
|  [04]   | Volume          | Root disk file on a loop device                          | Block volume of each machine vendor                    |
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

| [INDEX] | [KIND]              | [REQUEST]                                     | [COMPANIES]                | [OPERATIONS]                 |
| :-----: | :------------------ | :-------------------------------------------- | :------------------------- | :--------------------------- |
|  [01]   | Relational server   | Derived `main`, `instance(postgres, ...)`     | 1 to 10                    | Lifecycle, `Gate`, Move      |
|  [02]   | Database share      | `postgres({ extensions, structure })`         | 1 to 10                    | Share                        |
|  [03]   | Embedded database   | `sqlite()`                                    | 8 by year 2                | Render of volume and backup  |
|  [04]   | Cache               | `cache()`                                     | All but 4                  | Lifecycle, Share of a prefix |
|  [05]   | Kept key-value      | `kv()`                                        | 3, 4, 5, 9                 | Lifecycle                    |
|  [06]   | Queue               | `queue()`, `receive(queue)`                   | 1 to 10                    | Share                        |
|  [07]   | Stream              | `stream({ retention })`                       | 5, 7                       | Share                        |
|  [08]   | Object storage      | Derived from `forms`                          | 1 to 10                    | Lifecycle                    |
|  [09]   | Bucket and key      | `bucket({ public, expire, lock })`            | 1 to 10                    | Lifecycle, Share of a key    |
|  [10]   | State bucket        | Derived `<backend>-state`                     | 1 to 10                    | Bootstrap                    |
|  [11]   | Analytical database | `clickhouse({ structure, streams })`          | 4, 7, 10, with 6 by year 2 | Lifecycle, Share             |
|  [12]   | Vector index        | `extensions: ['vector']` of `postgres()`      | 3                          | Share                        |
|  [13]   | Time series         | `clickhouse({ structure, streams })`          | 5                          | Share                        |
|  [14]   | Search index        | `postgres({ extensions: ['pg_textsearch'] })` | 1, 2, 3, 9                 | Share                        |

Forms:

| [INDEX] | [KIND]              | [SELF_HOSTED]                                  | [HOSTED]                                                          |
| :-----: | :------------------ | :--------------------------------------------- | :---------------------------------------------------------------- |
|  [01]   | Relational server   | PostgreSQL, PgBouncer, a StatefulSet under K3s | `neon.postgres()`, `google.postgres()`                            |
|  [02]   | Database share      | Database and roles on its server               | Database and role in a Neon project                               |
|  [03]   | Embedded database   | SQLite or DuckDB, a file on a volume           | None: library inside its app                                      |
|  [04]   | Cache               | Valkey, one server every app's cache shares    | `aiven.cache()`, companies run ElastiCache and Upstash            |
|  [05]   | Kept key-value      | Valkey server per request, never evicting      | `azure.redis()`, Azure Managed Redis with AOF                     |
|  [06]   | Queue               | Work schema in its receiver's database         | None of its own: relational form                                  |
|  [07]   | Stream              | Work schema database on PostgreSQL             | None of its own: relational form                                  |
|  [08]   | Object storage      | SeaweedFS, RustFS under `members`              | `cloudflare.r2()`, `aws.s3()`, `google.storage()`, `azure.blob()` |
|  [09]   | Bucket and key      | Bucket and IAM key on SeaweedFS                | Bucket and key at its form, S3's `public` a distribution          |
|  [10]   | State bucket        | Files under home with `local` alone            | Bucket at its backend's object storage form                       |
|  [11]   | Analytical database | ClickHouse server, database and user           | ClickHouse Cloud                                                  |
|  [12]   | Vector index        | Extension pgvector in PostgreSQL's image       | Relational form, companies run turbopuffer                        |
|  [13]   | Time series         | Table of its app's analytical database         | Analytical form's                                                 |
|  [14]   | Search index        | `pg_textsearch` in PostgreSQL's image          | Relational form's, Cloud SQL's, self-hosted under Neon            |

## [04]-[NETWORKING]

Region sits here for BRIEF's Regions area, since routing, data residency, and cells reach a region through records and each machine vendor's regions.

Requests:

| [INDEX] | [KIND]             | [REQUEST]                                 | [COMPANIES]                      | [OPERATIONS]                        |
| :-----: | :----------------- | :---------------------------------------- | :------------------------------- | :---------------------------------- |
|  [01]   | DNS zone           | `zone: <vendor>.zone(domain)`             | 1 to 10                          | Lifecycle, `Import`, `Forget`       |
|  [02]   | DNS record         | Derived per route, mail domain, challenge | 1 to 10                          | Lifecycle                           |
|  [03]   | Certificate        | Derived per self-hosted host              | 1 to 10                          | `Create`, `Update` at renewal       |
|  [04]   | Edge host          | Derived per route                         | 1 to 10                          | Lifecycle, Move between forms       |
|  [05]   | Tunnel             | `forms: [cloudflare.tunnel()]`            | None named apart from edge       | Lifecycle                           |
|  [06]   | CDN cache          | Derived per tunnelled host                | 1 to 10, 6 on more CDNs than one | Lifecycle                           |
|  [07]   | Route              | `route(target, {...})`, derived           | 1 to 10                          | Render                              |
|  [08]   | Balancing          | `place(thing, { replicas })`              | 1 to 10                          | Render                              |
|  [09]   | Service address    | Process reference under `needs`           | 1 to 10                          | Render                              |
|  [10]   | Tailnet            | `network: tailscale.tailnet()`            | 1 to 10                          | Read alone                          |
|  [11]   | Tailnet key        | Derived per machine                       | 1 to 10                          | `Create`, `Delete`                  |
|  [12]   | Tailnet policy     | Derived tags, grants, routes, SSH rules   | 1 to 10                          | `Read`, `Update` under `If-Match`   |
|  [13]   | Client certificate | `route(target, { ca })`, `{ tcp }` port   | 4, 5                             | Render                              |
|  [14]   | Fixed egress       | Derived, no request                       | 1, 2, 3, 4, 6, 10                | Lifecycle of exit nodes             |
|  [15]   | Region             | None: second environment or one value     | 2, 4, 7, and 7 of 10 by year 2   | Move                                |
|  [16]   | Signed playback    | None                                      | 6                                | Lifecycle of its CDN's rule or keys |

Forms:

| [INDEX] | [KIND]             | [SELF_HOSTED]                                          | [HOSTED]                                                 |
| :-----: | :----------------- | :----------------------------------------------------- | :------------------------------------------------------- |
|  [01]   | DNS zone           | None: a zone sits at its vendor                        | Cloudflare, Route 53, Cloud DNS, Azure DNS, DigitalOcean |
|  [02]   | DNS record         | None: records sit at their zone's vendor               | Record at its zone's vendor, owned in state              |
|  [03]   | Certificate        | Engine's ACME DNS-01 order, renewed by ARI             | Cloudflare's certificate under its tunnel                |
|  [04]   | Edge host          | Records per machine, Traefik on each                   | `cloudflare.tunnel()`                                    |
|  [05]   | Tunnel             | Ingress machine over the tailnet, Traefik its edge     | Cloudflare Tunnel, connector token, CNAME per host       |
|  [06]   | CDN cache          | None: origin headers alone                             | Cloudflare Cache Rule, Bunny, Fastly                     |
|  [07]   | Route              | Traefik router, Gateway API route under K3s            | Host at its edge form                                    |
|  [08]   | Balancing          | Traefik on every machine over every replica            | Tunnel's nearest connector                               |
|  [09]   | Service address    | Container name, tailnet address, cluster Service       | None: an address inside its backend                      |
|  [10]   | Tailnet            | None stated                                            | Tailnet its Tailscale credential owns                    |
|  [11]   | Tailnet key        | None                                                   | Tailscale auth key                                       |
|  [12]   | Tailnet policy     | None                                                   | Fragment of Tailscale's policy file                      |
|  [13]   | Client certificate | Traefik client certificate check, TCP router by SNI    | None: Tunnel sends it to self-hosted edge                |
|  [14]   | Fixed egress       | Exit nodes holding movable addresses                   | None: vendors' movable addresses                         |
|  [15]   | Region             | Environment per region                                 | Regions of each machine vendor                           |
|  [16]   | Signed playback    | Path token by the proxy's `forwardAuth` to the gateway | Worker, Bunny token, Fastly snippet, CloudFront Function |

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
|  [07]   | Generated credential | Derived per share, `zirbana rotate`           | 1 to 10, rotation 3, 4, 5, 10 | Share, rotation by successor   |
|  [08]   | Vendor credential    | Derived per vendor module                     | 1 to 10                       | Bootstrap                      |
|  [09]   | Operator access      | `access: [grant(team, role)]`                 | 1 to 10                       | Read alone, `Update` of policy |
|  [10]   | Machine identity     | Derived host key, CI's workload identity      | 4, 5                          | `Create`, `Read`               |
|  [11]   | Device identity      | None                                          | 5                             | Unstated                       |
|  [12]   | Audit log            | None                                          | 1, 2, 4, 5, 10                | Unstated                       |
|  [13]   | GitHub App           | Derived at first apply                        | 1 to 10                       | `Create` by a person, `Read`   |

Forms:

| [INDEX] | [KIND]               | [SELF_HOSTED]                                  | [HOSTED]                                        |
| :-----: | :------------------- | :--------------------------------------------- | :---------------------------------------------- |
|  [01]   | Directory            | Zitadel                                        | None stated, companies run WorkOS, Clerk, Auth0 |
|  [02]   | Project and clients  | Zitadel project and OIDC clients               | None stated                                     |
|  [03]   | Tenant SSO and SCIM  | Zitadel organizations and identity providers   | Companies run WorkOS                            |
|  [04]   | Authorization        | Zitadel roles, companies run OpenFGA and OPA   | None stated                                     |
|  [05]   | Secret store         | Age records in its state bucket                | `doppler.project()`                             |
|  [06]   | Store token          | CI's age key as an Actions secret              | Doppler service token                           |
|  [07]   | Generated credential | Password per role or ACL user, successor kept  | Vendor's own rotation                           |
|  [08]   | Vendor credential    | None                                           | Token under its vendor's own variable name      |
|  [09]   | Operator access      | Tailnet SSH rules, age recipients              | Repository people, Tailscale policy             |
|  [10]   | Machine identity     | Engine's Ed25519 host key, companies run SPIRE | Tailscale workload identity federation          |
|  [11]   | Device identity      | No member stated, companies run step-ca        | None stated                                     |
|  [12]   | Audit log            | Engine's record of each act                    | None stated                                     |
|  [13]   | GitHub App           | None                                           | GitHub App by manifest flow, its key            |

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
|  [14]   | Connection drain    | Derived per release batch                   | 1, 2, 3, 5, 8     | `Cutover` of each batch                |

Forms:

| [INDEX] | [KIND]              | [SELF_HOSTED]                                             | [HOSTED]                                             |
| :-----: | :------------------ | :-------------------------------------------------------- | :--------------------------------------------------- |
|  [01]   | Image build         | BuildKit on its building daemon                           | None stated, companies run Depot and Blacksmith      |
|  [02]   | Registry            | Deployer's registry over SSH, K3s's registry              | Pulls from GHCR, `registry.digitalocean.com`, ECR    |
|  [03]   | Repository          | None                                                      | GitHub repository, imported                          |
|  [04]   | Actions secret      | None                                                      | GitHub Actions secret                                |
|  [05]   | Workflow file       | Committed file and `actions.lock`                         | None: file in its repository                         |
|  [06]   | Runner              | Daemon on a machine                                       | GitHub registration token                            |
|  [07]   | Release             | Release manifest and operation in its store               | None: engine's own steps                             |
|  [08]   | Rollback            | Kept manifests and image archives                         | None: engine's own steps                             |
|  [09]   | Preview             | Copy on its environment's machines                        | Companies run Neon branches                          |
|  [10]   | Structure migration | Diff tool against its server                              | Same diff against its hosted form                    |
|  [11]   | Drift               | `Read` of each kind                                       | None: each kind's own read                           |
|  [12]   | Cost                | Modeled from dated prices                                 | Vendor price APIs                                    |
|  [13]   | Feature flag        | OFREP served by flagd                                     | Companies run LaunchDarkly                           |
|  [14]   | Connection drain    | Proxy drain within route `timeout`, K3s `preStop` `sleep` | None: a connector's stop ends long-lived connections |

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

| [INDEX] | [KIND]              | [REQUEST]                                      | [COMPANIES]          | [OPERATIONS]                          |
| :-----: | :------------------ | :--------------------------------------------- | :------------------- | :------------------------------------ |
|  [01]   | Backup bucket       | `backup` of any object storage form            | 1 to 10              | Lifecycle                             |
|  [02]   | Backup              | Derived per stateful instance                  | 1 to 10              | `Create`, `Verify` by a tried restore |
|  [03]   | Restore to a time   | None: tried restores run daily, no restore act | 1 to 10              | `Copy`, `Verify`                      |
|  [04]   | Major upgrade       | `major` of an instance                         | None named           | `Update` inside its `window`          |
|  [05]   | Move of stored data | Change of form, machine, or `scheduling`       | 7 of 10 by year 2    | Move                                  |
|  [06]   | Data migration      | `once: 'release'`, `once: 'seed'`              | 3, 4, 6, 7, 8, 9, 10 | `Create`, `Gate`                      |
|  [07]   | Image archive       | Derived per release                            | 1 to 10              | `Create`, `Delete` past 5 releases    |

Forms:

| [INDEX] | [KIND]              | [SELF_HOSTED]                                      | [HOSTED]                                 |
| :-----: | :------------------ | :------------------------------------------------- | :--------------------------------------- |
|  [01]   | Backup bucket       | First backup at its backend's object storage form  | Any object storage form, with its bucket |
|  [02]   | Backup              | Each member form's own backup, a path per instance | Vendor's own history at Neon and Aiven   |
|  [03]   | Restore to a time   | Each member form's own restore                     | Vendor recovery                          |
|  [04]   | Major upgrade       | Conversion with each major's image, one-off job    | Majors its vendor serves                 |
|  [05]   | Move of stored data | Physical, logical, or dump and restore, derived    | Between forms                            |
|  [06]   | Data migration      | Container task per release, Job under K3s          | None: its app's own image                |
|  [07]   | Image archive       | OCI layout in its backup bucket                    | Backup bucket's form                     |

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
|  [08]   | SMS                 | None                                   | Within 1, 4, 5, 8    | Lifecycle of its sender, Runtime          |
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
|  [08]   | SMS                 | None: carriers alone deliver               | Telnyx, companies run Twilio                  |
|  [09]   | Payment events      | None: payments exist at a vendor alone     | Stripe event destination, companies run Adyen |
|  [10]   | Model call          | Serving by vLLM or SGLang on a GPU machine | Model providers' APIs, OpenRouter             |
|  [11]   | On-call destination | Repository issue                           | PagerDuty service                             |

## [12]-[GATEWAYS]

Requests:

| [INDEX] | [KIND]              | [REQUEST]                      | [COMPANIES] | [OPERATIONS]                           |
| :-----: | :------------------ | :----------------------------- | :---------- | :------------------------------------- |
|  [01]   | API gateway         | None                           | 10          | Unstated                               |
|  [02]   | Inference gateway   | None                           | 3           | Unstated                               |
|  [03]   | MQTT ingress        | `mqtt()` under `needs`         | 5           | Render                                 |
|  [04]   | Metered usage       | Derived from `keys({ limit })` | 10          | Runtime, Lifecycle of a meter          |
|  [05]   | Over-the-air update | None                           | 5           | Lifecycle, `Create` of each deployment |

Forms:

| [INDEX] | [KIND]              | [SELF_HOSTED]                                          | [HOSTED]                                   |
| :-----: | :------------------ | :----------------------------------------------------- | :----------------------------------------- |
|  [01]   | API gateway         | Forward authentication at Traefik                      | None stated                                |
|  [02]   | Inference gateway   | Companies run LiteLLM and Agent Router                 | Companies run Cloudflare AI Gateway        |
|  [03]   | MQTT ingress        | Eclipse Mosquitto behind a `{ tcp }` route on 8883     | Companies run vendor brokers               |
|  [04]   | Metered usage       | Gateway's count per key and minute into `<key>.events` | Stripe meter, its events sent by the relay |
|  [05]   | Over-the-air update | Mender server, Apache-2.0                              | Hosted Mender                              |

## [13]-[DATA_PIPELINES]

Requests:

| [INDEX] | [KIND]         | [REQUEST]                                       | [COMPANIES]          | [OPERATIONS]                 |
| :-----: | :------------- | :---------------------------------------------- | :------------------- | :--------------------------- |
|  [01]   | Standby        | `replicas` of a stateful instance's `place` row | 1, 2, 3, 4, 5, 8, 10 | Lifecycle, failover by lease |
|  [02]   | Change capture | `stream({ changes })`                           | 3                    | Runtime                      |
|  [03]   | Export         | `streams` of `clickhouse()` and of `bucket()`   | 1, 2, 4, 5, 7        | Runtime                      |

Forms:

| [INDEX] | [KIND]         | [SELF_HOSTED]                                   | [HOSTED]                       |
| :-----: | :------------- | :---------------------------------------------- | :----------------------------- |
|  [01]   | Standby        | PostgreSQL streaming standbys, lease failover   | Vendor's own high availability |
|  [02]   | Change capture | Mover over a `pgoutput` slot and publication    | Relational form's              |
|  [03]   | Export         | Mover from a stream into ClickHouse or a bucket | Analytical and bucket forms'   |

## [14]-[VENDOR_ROWS]

One row per kind and vendor, where a builder names the vendor, a hosted form of that kind needs it, or the kind holds no form but a vendor's; a vendor companies run with no builder takes a row once a builder enters.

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
|  [09]   | `[CLIENT]`        | Official SDK and crate, or spec source and format                     |
|  [10]   | `[BOUNDARY]`      | Provisioned, engine bootstrap, or runtime delivery side of its calls  |

### [14.1]-[COMPUTE_AND_NETWORK]

Azure and Google Cloud take a machine's access key inside their machine resource, as `osProfile` and `ssh-keys` metadata, so neither holds an access key row.

| [INDEX] | [KIND]           | [VENDOR]      | [OBJECT]                       |
| :-----: | :--------------- | :------------ | :----------------------------- |
|  [01]   | Rented machine   | DigitalOcean  | Droplet                        |
|  [02]   | Rented machine   | AWS           | EC2 instance                   |
|  [03]   | Rented machine   | Azure         | Virtual machine                |
|  [04]   | Rented machine   | Google Cloud  | Compute Engine instance        |
|  [05]   | Rented machine   | Incus         | Instance                       |
|  [06]   | Access key       | DigitalOcean  | SSH key                        |
|  [07]   | Access key       | AWS           | Key pair                       |
|  [08]   | Firewall         | DigitalOcean  | Firewall                       |
|  [09]   | Firewall         | AWS           | Security group                 |
|  [10]   | Firewall         | Azure         | Network security group         |
|  [11]   | Firewall         | Google Cloud  | Firewall rule                  |
|  [12]   | Volume           | DigitalOcean  | Volume                         |
|  [13]   | Volume           | AWS           | EBS volume                     |
|  [14]   | Volume           | Azure         | Managed disk                   |
|  [15]   | Volume           | Google Cloud  | Persistent disk                |
|  [16]   | Movable address  | DigitalOcean  | Reserved IP                    |
|  [17]   | Movable address  | AWS           | Elastic IP                     |
|  [18]   | Movable address  | Azure         | Public IP address              |
|  [19]   | Movable address  | Google Cloud  | Static external address        |
|  [20]   | DNS zone         | Cloudflare    | Zone                           |
|  [21]   | DNS record       | Cloudflare    | DNS record                     |
|  [22]   | Certificate      | Let's Encrypt | ACME order                     |
|  [23]   | Tunnel           | Cloudflare    | Tunnel and connector token     |
|  [24]   | CDN cache        | Cloudflare    | Cache Rule                     |
|  [25]   | CDN cache        | Bunny         | Pull zone                      |
|  [26]   | CDN cache        | Fastly        | Service                        |
|  [27]   | Tailnet          | Tailscale     | Tailnet                        |
|  [28]   | Tailnet key      | Tailscale     | Auth key                       |
|  [29]   | Tailnet policy   | Tailscale     | Policy file fragment           |
|  [30]   | Machine identity | Tailscale     | Workload identity credential   |
|  [31]   | Signed playback  | Cloudflare    | Worker on the custom domain    |
|  [32]   | Signed playback  | Bunny         | Pull zone token authentication |
|  [33]   | Signed playback  | Fastly        | Snippet and private dictionary |
|  [34]   | Signed playback  | AWS           | CloudFront Function            |
|  [35]   | Signed playback  | AWS           | CloudFront KeyValueStore       |
|  [36]   | DNS zone         | AWS           | Route 53 hosted zone           |
|  [37]   | DNS record       | AWS           | Route 53 record set            |
|  [38]   | DNS zone         | Google Cloud  | Cloud DNS managed zone         |
|  [39]   | DNS record       | Google Cloud  | Cloud DNS record set           |
|  [40]   | DNS zone         | Azure         | Azure DNS zone                 |
|  [41]   | DNS record       | Azure         | Azure DNS record set           |
|  [42]   | DNS zone         | DigitalOcean  | Domain                         |
|  [43]   | DNS record       | DigitalOcean  | Domain record                  |

Vendor documents and SDKs were read on 2026-11-29. Each `[INDEX]` below names the row above, and `[ROW]` does in the table splitting a row across lines.

Clients:

| [INDEX] | [BOUNDARY]  | [CLIENT]                                                                                                       |
| :-----: | :---------- | :------------------------------------------------------------------------------------------------------------- |
|  [01]   | Provisioned | Generated over DigitalOcean's `spec-ci/DigitalOcean-public.v2.yaml`, OpenAPI 3.0.0, no official Rust SDK       |
|  [02]   | Provisioned | `aws-sdk-cloudcontrol` over `AWS::EC2::Instance`, `aws-sdk-ec2` for reads by tag                               |
|  [03]   | Provisioned | Generated over `ComputeRP.json` 2026-04-01 and `virtualNetwork.json` 2026-05-01, Swagger 2.0, `azure_identity` |
|  [04]   | Provisioned | `google-cloud-compute-v1`, over Compute's Discovery revision 20261106                                          |
|  [05]   | Provisioned | Generated over `lxc/incus` `doc/rest-api.yaml`, Swagger 2.0, no Rust SDK                                       |
|  [06]   | Provisioned | DigitalOcean's generated client                                                                                |
|  [07]   | Provisioned | `aws-sdk-cloudcontrol` over `AWS::EC2::KeyPair`                                                                |
|  [08]   | Provisioned | DigitalOcean's generated client                                                                                |
|  [09]   | Provisioned | `aws-sdk-cloudcontrol` over `AWS::EC2::SecurityGroup`, `aws-sdk-ec2` for reads by tag                          |
|  [10]   | Provisioned | Generated over `virtualNetwork.json` 2026-05-01                                                                |
|  [11]   | Provisioned | `google-cloud-compute-v1`                                                                                      |
|  [12]   | Provisioned | DigitalOcean's generated client                                                                                |
|  [13]   | Provisioned | `aws-sdk-cloudcontrol` over `AWS::EC2::Volume` and `AWS::EC2::VolumeAttachment`, `aws-sdk-ec2` for reads       |
|  [14]   | Provisioned | Generated over `DiskRP.json` 2026-03-02, Swagger 2.0                                                           |
|  [15]   | Provisioned | `google-cloud-compute-v1`                                                                                      |
|  [16]   | Provisioned | DigitalOcean's generated client                                                                                |
|  [17]   | Provisioned | `aws-sdk-cloudcontrol` over `AWS::EC2::EIP` and `AWS::EC2::EIPAssociation`, `aws-sdk-ec2` for reads            |
|  [18]   | Provisioned | Generated over `virtualNetwork.json` 2026-05-01                                                                |
|  [19]   | Provisioned | `google-cloud-compute-v1`                                                                                      |
|  [20]   | Provisioned | Generated over `cloudflare/api-schemas` `openapi.json`, OpenAPI 3.0.3, since `cloudflare` 0.14.0 is unfinished |
|  [21]   | Provisioned | Cloudflare's generated client                                                                                  |
|  [22]   | Provisioned | `instant-acme` (`djc/instant-acme`, community), over RFC 8555 and RFC 9773 renewal information                 |
|  [23]   | Provisioned | Cloudflare's generated client                                                                                  |
|  [24]   | Provisioned | Cloudflare's generated client                                                                                  |
|  [25]   | Provisioned | Generated over `core-api-public-docs.b-cdn.net/docs/v3/public.json`, OpenAPI 3.0.0, no Rust SDK                |
|  [26]   | Provisioned | `fastly-api` (`fastly/fastly-rust`), official, generated from a Fastly OpenAPI document of unresolved location |
|  [27]   | Provisioned | Generated over `api.tailscale.com/api/v2?outputOpenapiSchema=true`, OpenAPI 3.1.0, no Rust SDK                 |
|  [28]   | Provisioned | Tailscale's generated client                                                                                   |
|  [29]   | Provisioned | Tailscale's generated client                                                                                   |
|  [30]   | Provisioned | Tailscale's generated client                                                                                   |
|  [31]   | Provisioned | Cloudflare's generated client                                                                                  |
|  [32]   | Provisioned | Bunny's generated client, its Rust signer absent from crates.io                                                |
|  [33]   | Provisioned | `fastly-api`                                                                                                   |
|  [34]   | Provisioned | `aws-sdk-cloudcontrol` over `AWS::CloudFront::Function`                                                        |
|  [35]   | Provisioned | `aws-sdk-cloudcontrol` over `AWS::CloudFront::KeyValueStore`, `aws-sdk-cloudfrontkeyvaluestore` for its keys   |
|  [36]   | Provisioned | `aws-sdk-route53`                                                                                              |
|  [37]   | Provisioned | `aws-sdk-route53`                                                                                              |
|  [38]   | Provisioned | `google-cloud-dns-v1`                                                                                          |
|  [39]   | Provisioned | `google-cloud-dns-v1`                                                                                          |
|  [40]   | Provisioned | Generated over `Microsoft.Network` `stable/2018-05-01/dns.json`, Swagger 2.0                                   |
|  [41]   | Provisioned | Same client as row [40]                                                                                        |
|  [42]   | Provisioned | Generated over DigitalOcean's `domains` paths                                                                  |
|  [43]   | Provisioned | Generated over DigitalOcean's `domains` paths                                                                  |

Operations:

| [INDEX] | [ROW] | [OPERATION_IDS]                                                                                                                  |
| :-----: | :---: | :------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | [01]  | `droplets_create`, `droplets_get`, `droplets_list`, `droplets_destroy`, `tags_assign_resources`                                  |
|  [02]   | [01]  | `dropletActions_post` (resize, rename, power, IPv6), `dropletActions_get`                                                        |
|  [03]   | [02]  | `CreateResource`, `GetResource`, `UpdateResource`, `DeleteResource`, `GetResourceRequestStatus`                                  |
|  [04]   | [02]  | `ListResourceRequests`, `DescribeInstances`                                                                                      |
|  [05]   | [03]  | `VirtualMachines_CreateOrUpdate`, `VirtualMachines_Get`, `VirtualMachines_Update`, `VirtualMachines_Delete`                      |
|  [06]   | [03]  | `ResourceGroups_CreateOrUpdate`, `VirtualNetworks_CreateOrUpdate`, `Subnets_CreateOrUpdate`                                      |
|  [07]   | [03]  | `NetworkInterfaces_CreateOrUpdate`                                                                                               |
|  [08]   | [04]  | `instances.insert`, `instances.get`, `instances.list`, `instances.delete`, `instances.setLabels`                                 |
|  [09]   | [04]  | `instances.setMetadata`, `instances.setMachineType`, `instances.stop`, `instances.start`, `zoneOperations.wait`                  |
|  [10]   | [05]  | `instances_post`, `instance_get`, `instances_get`, `instance_put`, `instance_patch`, `instance_post`                             |
|  [11]   | [05]  | `instance_delete`, `instance_state_put`, `operation_wait_get`                                                                    |
|  [12]   | [06]  | `sshKeys_create`, `sshKeys_get`, `sshKeys_list`, `sshKeys_update`, `sshKeys_delete`                                              |
|  [13]   | [07]  | Cloud Control's create, read, delete, and request status, with no update handler                                                 |
|  [14]   | [08]  | `firewalls_create`, `firewalls_get`, `firewalls_list`, `firewalls_update`, `firewalls_delete`                                    |
|  [15]   | [08]  | `firewalls_assign_droplets`, `firewalls_delete_droplets`                                                                         |
|  [16]   | [09]  | Cloud Control's five, rules inline as `SecurityGroupIngress` and `SecurityGroupEgress`, `DescribeSecurityGroups`                 |
|  [17]   | [10]  | `NetworkSecurityGroups_CreateOrUpdate`, `NetworkSecurityGroups_Get`, `NetworkSecurityGroups_UpdateTags`                          |
|  [18]   | [10]  | `NetworkSecurityGroups_Delete`, `SecurityRules_CreateOrUpdate`, `SecurityRules_Delete`                                           |
|  [19]   | [11]  | `firewalls.insert`, `firewalls.get`, `firewalls.list`, `firewalls.patch`, `firewalls.delete`, `globalOperations.wait`            |
|  [20]   | [12]  | `volumes_create`, `volumes_get`, `volumes_list`, `volumes_delete`, `volumeActions_post_byId`, `volumeActions_get`                |
|  [21]   | [13]  | Cloud Control's five on the volume, create, read, and delete on its attachment, `DescribeVolumes`                                |
|  [22]   | [14]  | `Disks_CreateOrUpdate`, `Disks_Get`, `Disks_Update`, `Disks_Delete`, attached by `VirtualMachines_Update`                        |
|  [23]   | [15]  | `disks.insert`, `disks.get`, `disks.list`, `disks.resize`, `disks.setLabels`, `disks.delete`                                     |
|  [24]   | [15]  | `instances.attachDisk`, `instances.detachDisk`, `zoneOperations.wait`                                                            |
|  [25]   | [16]  | `reservedIPs_create`, `reservedIPs_get`, `reservedIPs_list`, `reservedIPs_delete`                                                |
|  [26]   | [16]  | `reservedIPsActions_post` (assign, unassign), `reservedIPsActions_get`                                                           |
|  [27]   | [17]  | Cloud Control's five on the address, create, read, and delete on its association, `DescribeAddresses`                            |
|  [28]   | [18]  | `PublicIPAddresses_CreateOrUpdate`, `PublicIPAddresses_Get`, `PublicIPAddresses_UpdateTags`                                      |
|  [29]   | [18]  | `PublicIPAddresses_Delete`                                                                                                       |
|  [30]   | [19]  | `addresses.insert`, `addresses.get`, `addresses.list`, `addresses.setLabels`, `addresses.delete`                                 |
|  [31]   | [19]  | `regionOperations.wait`, `instances.addAccessConfig`, `instances.deleteAccessConfig`                                             |
|  [32]   | [20]  | `zones-get`, `zones-0-get`, `zones-post`                                                                                         |
|  [33]   | [21]  | `dns-records-for-a-zone-create-dns-record`, `dns-records-for-a-zone-list-dns-records`                                            |
|  [34]   | [21]  | `dns-records-for-a-zone-dns-record-details`, `dns-records-for-a-zone-patch-dns-record`                                           |
|  [35]   | [21]  | `dns-records-for-a-zone-delete-dns-record`, `dns-records-for-a-zone-batch-dns-records`                                           |
|  [36]   | [22]  | `newAccount`, `newOrder`, authorization and challenge `POST`s, `finalize`, certificate download, `renewalInfo`                   |
|  [37]   | [23]  | `cloudflare-tunnel-create-a-cloudflare-tunnel`, `cloudflare-tunnel-get-a-cloudflare-tunnel`                                      |
|  [38]   | [23]  | `cloudflare-tunnel-list-cloudflare-tunnels`, `cloudflare-tunnel-update-a-cloudflare-tunnel`                                      |
|  [39]   | [23]  | `cloudflare-tunnel-delete-a-cloudflare-tunnel`, `cloudflare-tunnel-get-a-cloudflare-tunnel-token`                                |
|  [40]   | [23]  | `cloudflare-tunnel-configuration-put-configuration`, `cloudflare-tunnel-clean-up-cloudflare-tunnel-connections`                  |
|  [41]   | [24]  | `getZoneEntrypointRuleset` at phase `http_request_cache_settings`, `createZoneRuleset`                                           |
|  [42]   | [24]  | `createZoneRulesetRule`, `updateZoneRulesetRule`, `deleteZoneRulesetRule`                                                        |
|  [43]   | [25]  | `PullZonePublic_Add`, `PullZonePublic_Index`, `PullZonePublic_IndexAll`, `PullZonePublic_UpdatePullZone`                         |
|  [44]   | [25]  | `PullZonePublic_Delete`, `PullZonePublic_AddHostname`, `PullZonePublic_RemoveHostname`                                           |
|  [45]   | [25]  | `PullZonePublic_AddEdgeRule`, `PullZonePublic_DeleteEdgeRule`, `PullZonePublic_PurgeCachePostByTag`                              |
|  [46]   | [26]  | `create_service`, `get_service_detail`, `search_service`, `update_service`, `delete_service`                                     |
|  [47]   | [26]  | `clone_service_version`, `validate_service_version`, `activate_service_version`, `deactivate_service_version`                    |
|  [48]   | [26]  | `create_domain`, `delete_domain`, `create_backend`, `update_backend`, `delete_backend`                                           |
|  [49]   | [27]  | `getTailnetSettings`                                                                                                             |
|  [50]   | [28]  | `createKey` with `keyType` `auth`, `getKey`, `listTailnetKeys`, `deleteKey`                                                      |
|  [51]   | [29]  | `getPolicyFile`, `validateAndTestPolicyFile`, `setPolicyFile`                                                                    |
|  [52]   | [30]  | `createKey` with `keyType` `federated`, `getKey`, `setKey`, `listTailnetKeys`, `deleteKey`                                       |
|  [53]   | [31]  | `worker-script-upload-worker-module`, `worker-script-download-worker`, `worker-script-delete-worker`, `worker-put-script-secret` |
|  [54]   | [31]  | `workers.domains.update`, `workers.domains.list`, `workers.domains.delete`, `worker-delete-script-secret`                        |
|  [55]   | [32]  | `PullZonePublic_UpdatePullZone` of `ZoneSecurityEnabled`, `ResetSecurityKeyEndpoint_ResetSecurityKey`, `PullZonePublic_Index`    |
|  [56]   | [33]  | `create_snippet`, `get_snippet`, `list_snippets`, `update_snippet`, `delete_snippet`, each under a cloned version                |
|  [57]   | [33]  | `create_dictionary`, `list_dictionaries`, `delete_dictionary`, `upsert_dictionary_item`, `delete_dictionary_item`                |
|  [58]   | [34]  | Cloud Control's five, `AutoPublish` publishing each change                                                                       |
|  [59]   | [35]  | Cloud Control's five, `PutKey` and `DeleteKey` under `IfMatch` of the store's `ETag`                                             |
|  [60]   | [36]  | `CreateHostedZone`, `GetHostedZone`, `ListHostedZonesByName`, `DeleteHostedZone`, `ChangeTagsForResource`                        |
|  [61]   | [37]  | `ChangeResourceRecordSets`, `ListResourceRecordSets`, `GetChange`                                                                |
|  [62]   | [38]  | `managedZones.create`, `managedZones.get`, `managedZones.list`, `managedZones.delete`                                            |
|  [63]   | [39]  | `changes.create`, `changes.get`, `resourceRecordSets.list`                                                                       |
|  [64]   | [40]  | `Zones_CreateOrUpdate`, `Zones_Get`, `Zones_ListByResourceGroup`, `Zones_Delete`                                                 |
|  [65]   | [41]  | `RecordSets_CreateOrUpdate`, `RecordSets_Get`, `RecordSets_ListByDnsZone`, `RecordSets_Delete`                                   |
|  [66]   | [42]  | `domains_create`, `domains_get`, `domains_list`, `domains_delete`                                                                |
|  [67]   | [43]  | `domains_create_record`, `domains_patch_record`, `domains_list_records`, `domains_delete_record`                                 |

Lifecycle:

| [INDEX] | [LIFECYCLE]                                                                                                                  |
| :-----: | :--------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Typed Rust: `region`, `image`, `user_data`, `ssh_keys`, `vpc_uuid` replace, size and name by actions, create `202` polled    |
|  [02]   | Registry schema: `ImageId`, `KeyName`, `SubnetId`, and 15 more create-only, `PublicIp` and `State` read-only                 |
|  [03]   | ARM, `readOnly`, `x-ms-secret`, typed Rust for `computerName`, `adminUsername`, `customData`, create-only in prose alone     |
|  [04]   | Typed Rust: protos hold no `field_behavior`, labels under `labelFingerprint`, metadata under its `fingerprint`               |
|  [05]   | Typed Rust: no mutability mark, `instance_put` replaces and `instance_patch` merges, each change a background operation      |
|  [06]   | Typed Rust: `public_key` create-only, `name` alone in the `sshKeys_update` body                                              |
|  [07]   | Registry schema: `KeyName`, `KeyType`, `PublicKeyMaterial`, `Tags` create-only, no update handler                            |
|  [08]   | Typed Rust: `firewalls_update` a `PUT` of the whole firewall, Droplets bound by their own calls                              |
|  [09]   | Registry schema: `GroupName`, `GroupDescription`, `VpcId` create-only, `GroupId` read-only                                   |
|  [10]   | ARM, `readOnly`, no `x-ms-mutability` in `virtualNetwork.json`, create long-running by `azure-async-operation`               |
|  [11]   | Typed Rust: no `field_behavior`, rules changed in place by `firewalls.patch`                                                 |
|  [12]   | Typed Rust: `name`, `region` set at create, size, attach, and detach by actions                                              |
|  [13]   | Registry schema: no create-only property on the volume, every attachment property create-only                                |
|  [14]   | ARM, `readOnly`, `creationData` create-only in prose alone, create long-running by `location`                                |
|  [15]   | Typed Rust: size by `disks.resize`, labels under `labelFingerprint`                                                          |
|  [16]   | Typed Rust: `region` set at create, assignment by actions, create answering `202`                                            |
|  [17]   | Registry schema: `NetworkBorderGroup`, `Address`, `IpamPoolId`, `TransferAddress` create-only, `AllocationId` read-only      |
|  [18]   | ARM, `readOnly`, create long-running by `azure-async-operation`, bound by its network interface                              |
|  [19]   | Typed Rust: labels under `labelFingerprint`, bound by an instance's access config                                            |
|  [20]   | Typed Rust: `name` and `type` `full` at create, `name_servers` an output of the create                                       |
|  [21]   | Typed Rust: `readOnly` marks computed `content` alone, no create-only mark                                                   |
|  [22]   | Typed Rust over RFC 8555 order states `pending`, `ready`, `processing`, `valid`, `invalid`                                   |
|  [23]   | Typed Rust: `config_src` `cloudflare` at create, `name` by update, ingress by its configuration `PUT`                        |
|  [24]   | Typed Rust: one entrypoint ruleset per zone and phase, its rules added, patched, and deleted one by one                      |
|  [25]   | Typed Rust: settings by `PullZonePublic_UpdatePullZone`, hostnames and edge rules by their own calls                         |
|  [26]   | Typed Rust: settings under numbered versions, a change cloned, validated, and activated                                      |
|  [27]   | None: read alone                                                                                                             |
|  [28]   | Typed Rust: every field create-only, since `setKey` serves OAuth clients and federated identities, expiry 90 days by default |
|  [29]   | Typed Rust over one HuJSON document, engine entries under `tagOwners`, `grants`, `autoApprovers`, `ssh`                      |
|  [30]   | Typed Rust: `issuer`, `subject`, `audience`, `scopes`, `tags` set at create and changed by `setKey`                          |
|  [31]   | Typed Rust: script module and its R2 binding replaced whole by each upload, secrets written by name and never read           |
|  [32]   | Typed Rust: `ZoneSecurityKey` absent from add and update bodies, written by its reset call alone, one key per zone           |
|  [33]   | Typed Rust: snippet and dictionary per activated service version, items versionless, `write_only` set at create              |
|  [34]   | Registry schema `createOnlyProperties`, its code changed in place and published by `AutoPublish`                             |
|  [35]   | Registry schema `createOnlyProperties`, its keys versioned by the store's `ETag`, 5 MB at most                               |
|  [36]   | Typed Rust: `CallerReference` once per create, and a name Route 53 holds more than once                                      |
|  [37]   | Typed Rust: a change batch atomic, its `DELETE` naming the exact values, waited to `INSYNC`                                  |
|  [38]   | Typed Rust: zone `name` unique in its project, `dnsName` not                                                                 |
|  [39]   | Typed Rust: a change atomic, deletions matching exactly, waited to `done`                                                    |
|  [40]   | Typed Rust: zone name unique in its resource group                                                                           |
|  [41]   | Typed Rust: one set per call under `If-Match` of its `etag`, or `If-None-Match: *`                                           |
|  [42]   | Typed Rust: domain name its path key                                                                                         |
|  [43]   | Typed Rust: one record per call, no condition                                                                                |

Identity and mark:

| [INDEX] | [IDENTITY]                                                | [MARK]                                         |
| :-----: | :-------------------------------------------------------- | :--------------------------------------------- |
|  [01]   | Integer `id`, `name` not unique                           | Droplet `tags`                                 |
|  [02]   | `InstanceId`                                              | Tags, set at create and updatable              |
|  [03]   | Caller-named resource ID                                  | Tags                                           |
|  [04]   | `name` in its project, in its zone under `ZonalOnly` DNS  | Labels                                         |
|  [05]   | `name` in its project                                     | `user.*` config key, searchable                |
|  [06]   | `id` or `fingerprint`, each addressing `sshKeys_get`      | `name` alone                                   |
|  [07]   | `KeyName`, `KeyPairId`                                    | Tags at create alone                           |
|  [08]   | UUID `id`, `name`                                         | `name`, its `tags` naming target Droplets      |
|  [09]   | `Id`                                                      | Tags, set at create and updatable              |
|  [10]   | Caller-named resource ID                                  | Tags                                           |
|  [11]   | `name` in its project                                     | `description`, since `Firewall` holds no label |
|  [12]   | UUID `id`, `name` lowercase up to 64 characters           | Volume `tags`                                  |
|  [13]   | `VolumeId`, attachment by `VolumeId` and `InstanceId`     | Volume tags, none on an attachment             |
|  [14]   | Caller-named resource ID                                  | Tags                                           |
|  [15]   | `name` in project and zone                                | Labels                                         |
|  [16]   | Address itself                                            | None: no tag or name, `project_id` alone       |
|  [17]   | `PublicIp`, `AllocationId`                                | Tags                                           |
|  [18]   | Caller-named resource ID                                  | Tags                                           |
|  [19]   | `name` in project and region                              | Labels                                         |
|  [20]   | Zone `id`, `name`                                         | None: found by `name`, forgotten at removal    |
|  [21]   | Record `id` in its zone                                   | `comment` on every plan, tags from Pro up      |
|  [22]   | Account URL by its key, order URL, certificate identifier | None: a CA object holds no mark                |
|  [23]   | UUID `id`, `name`                                         | `name`, no tags                                |
|  [24]   | Ruleset `id`, rule `id` and `ref`                         | Rule `ref` and `description`                   |
|  [25]   | Integer `Id`, `Name`                                      | `Name`, edge rule `Description`                |
|  [26]   | Service `id`, `name` searchable                           | `comment`                                      |
|  [27]   | Tailnet ID, `-` for the credential's own                  | None: a person's tailnet                       |
|  [28]   | Key `id`, embedded in the key                             | `description`, up to 50 characters             |
|  [29]   | Tailnet's one policy file and its `ETag`                  | Engine tags `tag:<backend>-<environment>`      |
|  [30]   | Key `id`                                                  | `description`                                  |
|  [31]   | Script name, custom domain `id`                           | Script name                                    |
|  [32]   | Integer `Id`, `Name`                                      | `Name`                                         |
|  [33]   | Snippet and dictionary `id`, `name` per version           | `name`, version `comment`                      |
|  [34]   | `Name` unique per account, `FunctionARN`                  | `Name`, `Comment`                              |
|  [35]   | `Name` unique per account, `Arn`                          | `Name`, `Comment`                              |
|  [36]   | Hosted zone `Id`, name held more than once                | Hosted zone tags                               |
|  [37]   | Name and type in its zone                                 | None: state alone                              |
|  [38]   | Zone `name` unique per project                            | Zone `labels`                                  |
|  [39]   | Name and type in its zone                                 | None: state alone                              |
|  [40]   | Zone name per resource group                              | Zone tags                                      |
|  [41]   | Name and type in its zone                                 | Record set `metadata`                          |
|  [42]   | Domain name                                               | None: state alone                              |
|  [43]   | Record `id`                                               | None: state alone                              |

Idempotency and secrets:

| [INDEX] | [IDEMPOTENCY]                                             | [SECRET_RETURN]                                                    |
| :-----: | :-------------------------------------------------------- | :----------------------------------------------------------------- |
|  [01]   | None: `Idempotency-Key` names one preview operation alone | None, `user_data` absent from reads                                |
|  [02]   | `ClientToken`, 36 hours after use                         | None with an imported key                                          |
|  [03]   | `PUT` on its resource ID                                  | `adminPassword` under `x-ms-secret`, unset with keys               |
|  [04]   | `requestId` UUID, retention unstated, name unique         | None: `ssh-keys` metadata public                                   |
|  [05]   | Name in its project, `409` among create answers           | None                                                               |
|  [06]   | None named                                                | None: public key alone                                             |
|  [07]   | `ClientToken`, 36 hours, `KeyName` unique                 | None with `PublicKeyMaterial`, else Parameter Store `/ec2/keypair` |
|  [08]   | None named                                                | None                                                               |
|  [09]   | `ClientToken`, 36 hours                                   | None                                                               |
|  [10]   | `PUT` on its resource ID                                  | None                                                               |
|  [11]   | `requestId`, name unique                                  | None                                                               |
|  [12]   | None named                                                | None                                                               |
|  [13]   | `ClientToken`, 36 hours                                   | None                                                               |
|  [14]   | `PUT` on its resource ID                                  | None                                                               |
|  [15]   | `requestId`, name unique                                  | None                                                               |
|  [16]   | None named                                                | None                                                               |
|  [17]   | `ClientToken`, 36 hours                                   | None                                                               |
|  [18]   | `PUT` on its resource ID                                  | None                                                               |
|  [19]   | `requestId`, name unique                                  | None                                                               |
|  [20]   | Not applicable                                            | None                                                               |
|  [21]   | None named                                                | None                                                               |
|  [22]   | Boulder reuses an unexpired `pending` or `ready` order    | None: account and certificate keys made locally                    |
|  [23]   | None named                                                | Connector token on every read of its token operation               |
|  [24]   | None named                                                | None                                                               |
|  [25]   | None named                                                | `ZoneSecurityKey` on every read                                    |
|  [26]   | None named in the SDK                                     | None                                                               |
|  [27]   | Not applicable                                            | None                                                               |
|  [28]   | None named                                                | Key at create alone                                                |
|  [29]   | `If-Match` on its `ETag`, or `ts-default`                 | None                                                               |
|  [30]   | None named                                                | Unresolved: whether the create answer holds a `key`                |
|  [31]   | None named                                                | None: secrets never read back                                      |
|  [32]   | None named                                                | `ZoneSecurityKey` on every read                                    |
|  [33]   | None named in the SDK                                     | None: a private dictionary's items never read back                 |
|  [34]   | None named                                                | None                                                               |
|  [35]   | Name unique per account                                   | None                                                               |
|  [36]   | `CallerReference`                                         | None                                                               |
|  [37]   | None: its change id                                       | None                                                               |
|  [38]   | Zone `name`, `clientOperationId`                          | None                                                               |
|  [39]   | `clientOperationId`                                       | None                                                               |
|  [40]   | Zone name in its group, `If-None-Match: *`                | None                                                               |
|  [41]   | `If-Match`, `If-None-Match: *`                            | None                                                               |
|  [42]   | Domain name                                               | None                                                               |
|  [43]   | None                                                      | None                                                               |

Recovery:

| [INDEX] | [RECOVERY]                                                                                                      |
| :-----: | :-------------------------------------------------------------------------------------------------------------- |
|  [01]   | `droplets_list` by `tag_name` of its mark                                                                       |
|  [02]   | `GetResourceRequestStatus` by request token, `ListResourceRequests` for 7 days, else `DescribeInstances` by tag |
|  [03]   | `VirtualMachines_Get` of its resource ID                                                                        |
|  [04]   | `instances.get` by name                                                                                         |
|  [05]   | `instance_get` by name, then its `user.*` key                                                                   |
|  [06]   | `sshKeys_get` by the engine key's fingerprint                                                                   |
|  [07]   | `GetResource` by `KeyName`                                                                                      |
|  [08]   | `firewalls_list` matched on name, since it takes no filter                                                      |
|  [09]   | `GetResourceRequestStatus`, else `DescribeSecurityGroups` by tag                                                |
|  [10]   | `NetworkSecurityGroups_Get` of its resource ID                                                                  |
|  [11]   | `firewalls.get` by name                                                                                         |
|  [12]   | `volumes_list` by `name` and `region`                                                                           |
|  [13]   | `GetResourceRequestStatus`, else `DescribeVolumes` by tag                                                       |
|  [14]   | `Disks_Get` of its resource ID                                                                                  |
|  [15]   | `disks.get` by name                                                                                             |
|  [16]   | Created assigned to its Droplet, then `reservedIPs_list` matched on `droplet.id`                                |
|  [17]   | `GetResourceRequestStatus`, else `DescribeAddresses` by tag                                                     |
|  [18]   | `PublicIPAddresses_Get` of its resource ID                                                                      |
|  [19]   | `addresses.get` by name                                                                                         |
|  [20]   | `zones-get` by `name` and `account.id`                                                                          |
|  [21]   | `dns-records-for-a-zone-list-dns-records` by `name`, `type`, and `comment.exact`                                |
|  [22]   | `newAccount` with `onlyReturnExisting`, `newOrder` again for its reused order, no listing of certificates       |
|  [23]   | `cloudflare-tunnel-list-cloudflare-tunnels` by `name` with `is_deleted` false                                   |
|  [24]   | `getZoneEntrypointRuleset`, its rules matched on `ref`                                                          |
|  [25]   | `PullZonePublic_IndexAll` by `search` on its name                                                               |
|  [26]   | `search_service` by name, then its `comment`                                                                    |
|  [27]   | Not applicable                                                                                                  |
|  [28]   | `listTailnetKeys` matched on `description`, an unrecorded match deleted by an approved plan before a new key    |
|  [29]   | `getPolicyFile`, its fragment compared under the `ETag` read                                                    |
|  [30]   | `listTailnetKeys` with `all`, matched on `description`                                                          |
|  [31]   | `workers.domains.list` and `worker-list-script-secrets`, matched on script name                                 |
|  [32]   | `PullZonePublic_Index` of its zone, its key compared                                                            |
|  [33]   | `list_snippets` and `list_dictionaries` of the active version, matched on name                                  |
|  [34]   | `GetResourceRequestStatus`, else `ListFunctions` matched on `Name`                                              |
|  [35]   | `GetResourceRequestStatus`, else `ListKeyValueStores` matched on `Name`                                         |
|  [36]   | Replay of its `CallerReference`, else `ListHostedZonesByName` by recorded id                                    |
|  [37]   | `GetChange` of its id, else `ListResourceRecordSets` by name and type                                           |
|  [38]   | `managedZones.get` of its name                                                                                  |
|  [39]   | `changes.get` of its id, else `resourceRecordSets.list` by name and type                                        |
|  [40]   | `Zones_Get` by name in its group                                                                                |
|  [41]   | `RecordSets_Get`, its `etag` compared                                                                           |
|  [42]   | `domains_get` by name                                                                                           |
|  [43]   | `domains_list_records` by name and type, values matched                                                         |

Facts each row above leans on:
- Cloud Control keeps a `ClientToken` 36 hours after use and its requests 7 days, and `RunInstances`' own token is regional or zonal by placement
- Compute Engine's `requestId` text and reference page state no retention, and names are unique within a location in a project, so the name is the key
- Azure's `SshPublicKey.keyData` text names `ssh-rsa` alone, where Microsoft Learn lists Ed25519 among supported keys
- Cloudflare's entrypoint `PUT` takes no `If-Match`, so the engine writes its cache rules one by one and never the whole ruleset
- Cloudflare's tags need Pro and up, and comments hold 100 characters on Free, so a record's mark is its comment
- Let's Encrypt issues 5 certificates per exact set of identifiers per 7 days and 300 orders per account per 3 hours, and supplies no `orders` field
- `listTailnetKeys` without `all` lists a user token's own keys, or every OAuth client or federated identity for a token derived from one
- Workers bind R2 and take custom domains on the free plan, where `is_timed_hmac_valid_v0` needs Pro, a TTL literal, and runs after URL rewrites
- HLS segments keep a path token, since relative URIs drop a query token and Enterprise alone strips a parameter from a cache key
- Bunny holds one key per zone, so a reset refuses every outstanding URL, where Fastly's dictionary keeps keys valid by id through a rotation
- CloudFront holds 10 public keys per account and signs a prefix by cookies alone, so a Function over a KeyValueStore checks the path token
- Self-hosted playback checks the path token by the proxy's `forwardAuth` to the gateway, since a presigned URL covers one key
- Signed playback URLs are signed at run time by the gateway, and no app reads a signing key
- Unresolved: Bunny's path token in its origin request and cache key, and Fastly's plan gating
- Unresolved: uniqueness of a bunny.net pull zone `Name`, a Fastly service `name`, and a DigitalOcean volume `name` in its region
- Unresolved: `UserData` change under Cloud Control's `AWS::EC2::Instance` handler, and its answer to an `AvailabilityZone` change of a volume

`[ACCEPTANCE]` stays open on every row, since no live case has run.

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
|  [15]   | Bucket and key      | AWS              | CloudFront distribution       |
|  [16]   | Bucket and key      | AWS              | Origin access control         |
|  [17]   | Bucket and key      | AWS              | Bucket policy                 |
|  [18]   | Bucket and key      | AWS              | ACM certificate               |
|  [19]   | Relational server   | Google Cloud     | Cloud SQL instance            |
|  [20]   | Database share      | Google Cloud     | Database and user             |
|  [21]   | Kept key-value      | Azure            | Managed Redis cluster         |
|  [22]   | Kept key-value      | Azure            | Managed Redis database        |

Vendor documents and SDKs were read on 2026-11-29. Each `[INDEX]` below names the row above, and `[ROW]` does in the table splitting a row across lines.

Clients:

| [INDEX] | [BOUNDARY]  | [CLIENT]                                                                                                               |
| :-----: | :---------- | :--------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Provisioned | Generated over `neon.com/api_spec/release/v2.json`, OpenAPI 3.0.3                                                      |
|  [02]   | Provisioned | Neon's generated client                                                                                                |
|  [03]   | Provisioned | Neon's generated client                                                                                                |
|  [04]   | Provisioned | Generated over `api.aiven.io/doc/openapi.json`, OpenAPI 3.0.1                                                          |
|  [05]   | Provisioned | Generated over `cloudflare/api-schemas` `openapi.json`, OpenAPI 3.0.3, objects by `aws-sdk-s3`                         |
|  [06]   | Provisioned | Cloudflare's generated client                                                                                          |
|  [07]   | Provisioned | `aws-sdk-cloudcontrol` over `AWS::S3::Bucket`, objects by `aws-sdk-s3`                                                 |
|  [08]   | Provisioned | `aws-sdk-cloudcontrol` over `AWS::IAM::User`, `aws-sdk-iam` for keys, since `AWS::IAM::AccessKey` holds no handlers    |
|  [09]   | Provisioned | `google-cloud-storage` `StorageControl`                                                                                |
|  [10]   | Provisioned | Generated over Discovery `storage/v1`, absent from `google-cloud-storage`, `google-cloud-iam-admin-v1` for its account |
|  [11]   | Provisioned | Generated over Microsoft.Storage 2026-09-01 `openapi.json`, Swagger 2.0, objects by `azure_storage_blob`               |
|  [12]   | Provisioned | Assembled from B2 Native API v4 pages at `backblaze.com/apidocs`, OpenAPI 3.0.0 per page                               |
|  [13]   | Provisioned | B2's assembled client                                                                                                  |
|  [14]   | Provisioned | Generated over `api.clickhouse.cloud/v1`, OpenAPI 3.1.1, compile unresolved, databases and users by SQL                |
|  [15]   | Provisioned | `aws-sdk-cloudcontrol` over `AWS::CloudFront::Distribution`, `aws-sdk-cloudfront` for status, waits, and listings      |
|  [16]   | Provisioned | `aws-sdk-cloudcontrol` over `AWS::CloudFront::OriginAccessControl`                                                     |
|  [17]   | Provisioned | `aws-sdk-cloudcontrol` over `AWS::S3::BucketPolicy`                                                                    |
|  [18]   | Provisioned | `aws-sdk-cloudcontrol` over `AWS::CertificateManager::Certificate` in `us-east-1`, `aws-sdk-acm` for its record        |
|  [19]   | Provisioned | `google-cloud-sql-v1` `SqlInstancesService`, polled by `SqlOperationsService`                                          |
|  [20]   | Provisioned | `google-cloud-sql-v1` `SqlDatabasesService`, `SqlUsersService`, grants by SQL                                          |
|  [21]   | Provisioned | Generated over Microsoft.Cache `redisenterprise.json`, Swagger 2.0                                                     |
|  [22]   | Provisioned | Microsoft.Cache's generated client                                                                                     |

Operations:

| [INDEX] | [ROW] | [OPERATION_IDS]                                                                                                       |
| :-----: | :---: | :-------------------------------------------------------------------------------------------------------------------- |
|  [01]   | [01]  | `createProject`, `getProject`, `updateProject`, `deleteProject`, `listProjects`, `recoverProject`                     |
|  [02]   | [01]  | `getProjectOperation`, `listProjectOperations`                                                                        |
|  [03]   | [02]  | `createProjectBranchDatabase`, `getProjectBranchDatabase`, `updateProjectBranchDatabase`                              |
|  [04]   | [02]  | `deleteProjectBranchDatabase`, `createProjectBranchRole`, `getProjectBranchRole`, `deleteProjectBranchRole`           |
|  [05]   | [02]  | `getProjectBranchRolePassword`, `resetProjectBranchRolePassword`                                                      |
|  [06]   | [03]  | `createProjectBranch`, `getProjectBranch`, `updateProjectBranch`, `deleteProjectBranch`, `listProjectBranches`        |
|  [07]   | [04]  | `ServiceCreate`, `ServiceGet`, `ServiceUpdate`, `ServiceDelete`, `ServiceList`, `ProjectServiceTagsReplace`           |
|  [08]   | [04]  | `ServiceUserCreate`, `ServiceUserGet`, `ServiceUserCredentialsModify`, `ServiceUserDelete`                            |
|  [09]   | [05]  | `r2-create-bucket`, `r2-get-bucket`, `r2-patch-bucket`, `r2-delete-bucket`, `r2-list-buckets`                         |
|  [10]   | [05]  | `r2-put-bucket-cors-policy`, `r2-put-bucket-lifecycle-configuration`, `r2-put-bucket-lock-configuration`              |
|  [11]   | [05]  | `r2-put-bucket-public-policy`                                                                                         |
|  [12]   | [06]  | `account-api-tokens-create-token`, `account-api-tokens-token-details`, `account-api-tokens-update-token`              |
|  [13]   | [06]  | `account-api-tokens-delete-token`, `account-api-tokens-list-tokens`, `account-api-tokens-list-permission-groups`      |
|  [14]   | [07]  | `CreateResource`, `GetResource`, `UpdateResource`, `DeleteResource`, `GetResourceRequestStatus`                       |
|  [15]   | [08]  | Cloud Control's five on the user and its inline `Policies`                                                            |
|  [16]   | [08]  | `CreateAccessKey`, `ListAccessKeys`, `UpdateAccessKey`, `DeleteAccessKey`                                             |
|  [17]   | [09]  | `create_bucket`, `get_bucket`, `update_bucket`, `delete_bucket`, `list_buckets`, `get_iam_policy`, `set_iam_policy`   |
|  [18]   | [10]  | `storage.projects.hmacKeys.create`, `storage.projects.hmacKeys.get`, `storage.projects.hmacKeys.list`                 |
|  [19]   | [10]  | `storage.projects.hmacKeys.update`, `storage.projects.hmacKeys.delete`                                                |
|  [20]   | [10]  | `CreateServiceAccount`, `GetServiceAccount`, `DeleteServiceAccount`                                                   |
|  [21]   | [11]  | `StorageAccounts_Create`, `StorageAccounts_GetProperties`, `StorageAccounts_Update`, `StorageAccounts_Delete`         |
|  [22]   | [11]  | `StorageAccounts_CheckNameAvailability`, `StorageAccounts_ListKeys`, `StorageAccounts_RegenerateKey`                  |
|  [23]   | [11]  | `BlobContainers_Create`, `BlobContainers_Get`, `BlobContainers_Update`, `BlobContainers_Delete`                       |
|  [24]   | [11]  | `ManagementPolicies_CreateOrUpdate`                                                                                   |
|  [25]   | [12]  | `b2_authorize_account`, `b2_create_bucket`, `b2_list_buckets`, `b2_update_bucket`, `b2_delete_bucket`                 |
|  [26]   | [13]  | `b2_create_key`, `b2_list_keys`, `b2_delete_key`                                                                      |
|  [27]   | [14]  | `instanceCreate`, `instanceGet`, `instanceUpdate`, `instanceStateUpdate`, `instanceScalingUpdate`                     |
|  [28]   | [14]  | `instanceDelete`, `instanceGetList`, `instancePasswordUpdate`                                                         |
|  [29]   | [15]  | Cloud Control's five, `GetDistribution` under its `DistributionDeployed` waiter, `ListDistributions`                  |
|  [30]   | [15]  | `UpdateDistribution` and `DeleteDistribution` under `IfMatch`, `ListDomainConflicts`, `UpdateDomainAssociation`       |
|  [31]   | [16]  | Cloud Control's five, `ListOriginAccessControls`                                                                      |
|  [32]   | [17]  | Cloud Control's five                                                                                                  |
|  [33]   | [18]  | Cloud Control's five, `DescribeCertificate` under its `CertificateValidated` waiter                                   |
|  [34]   | [19]  | `Insert`, `Get`, `Patch`, `Delete`, `List` of `SqlInstancesService`, `Get` of `SqlOperationsService`                  |
|  [35]   | [20]  | `Insert`, `Get`, `Patch`, `Delete` of `SqlDatabasesService`, `Insert`, `Get`, `Update`, `Delete` of `SqlUsersService` |
|  [36]   | [21]  | `RedisEnterprise_Create`, `RedisEnterprise_Get`, `RedisEnterprise_Update`, `RedisEnterprise_Delete`                   |
|  [37]   | [22]  | `Databases_Create`, `Databases_Get`, `Databases_Update`, `Databases_ListKeys`, `Databases_Export`, `Databases_Import` |

Lifecycle:

| [INDEX] | [LIFECYCLE]                                                                                                               |
| :-----: | :------------------------------------------------------------------------------------------------------------------------ |
|  [01]   | Typed Rust: `region_id`, `pg_version`, `org_id` absent from the update body, each change polled by its operations         |
|  [02]   | Typed Rust: database `name` and `owner_name` update in place, a role holds no update call                                 |
|  [03]   | Typed Rust: `parent_id`, `parent_lsn`, `parent_timestamp`, `init_source` create-only, `expires_at` in early access        |
|  [04]   | Typed Rust: `service_name`, `service_type`, `static_ips`, `service_integrations` create-only, unprotected before delete   |
|  [05]   | Typed Rust: `name`, `locationHint`, jurisdiction create-only, storage class, CORS, lifecycle, and lock by own calls       |
|  [06]   | Typed Rust: `name`, `policies`, `condition`, `not_before`, `expires_on`, `status` update in place                         |
|  [07]   | Registry schema: `BucketName` create-only, `Arn` and domains read-only, `AccessControl` and transitions write-only        |
|  [08]   | Registry schema: `UserName` create-only, typed Rust for keys, with `Status` alone updatable                               |
|  [09]   | `field_behavior`: `name` identifier, `project` and `location` immutable, `bucket_id` and times output-only                |
|  [10]   | Typed Rust: fields create-only but `state`, `INACTIVE` before delete, usable up to 60 seconds after create                |
|  [11]   | Typed Rust: `location`, `isHnsEnabled`, `isNfsV3Enabled` create-only, no `x-ms-mutability` mark, create long-running      |
|  [12]   | Typed Rust: `bucketName` create-only, `fileLockEnabled` enabled once and never disabled, updates under `ifRevisionIs`     |
|  [13]   | Typed Rust: every field create-only, since no update call exists                                                          |
|  [14]   | Typed Rust: `provider`, `region`, `tier`, `backupId`, `byocId` absent from the patch body, stopped before delete          |
|  [15]   | Registry schema: no create-only property, `Id` and `DomainName` read-only, disabled and `Deployed` before its delete      |
|  [16]   | Registry schema: no create-only property, `Id` read-only, its delete refused while a distribution names it                |
|  [17]   | Registry schema: `Bucket` create-only, one whole policy granting `cloudfront.amazonaws.com` under `AWS:SourceArn`         |
|  [18]   | Registry schema: `DomainName`, `SubjectAlternativeNames`, `KeyAlgorithm` create-only, issued or timed out within 72 hours |
|  [19]   | `field_behavior`: `name`, `region` immutable, `databaseVersion` raised in place, each change a long-running operation     |
|  [20]   | `field_behavior`: database and user `name` identifiers, a user's password write-only                                      |
|  [21]   | ARM metadata: `location`, `sku` family create-only, create long-running                                                   |
|  [22]   | Typed Rust: `clusteringPolicy` updatable from `NoCluster` alone, `evictionPolicy` and `persistence` updatable             |

Identity and mark:

| [INDEX] | [IDENTITY]                                                       | [MARK]                                             |
| :-----: | :--------------------------------------------------------------- | :------------------------------------------------- |
|  [01]   | Generated `id`, `name` not unique                                | None: a project holds no tag                       |
|  [02]   | Project, branch, and PostgreSQL name                             | None in Neon's API                                 |
|  [03]   | Generated `br-` id, `name` searchable                            | Annotations, at most 50 pairs, set at create       |
|  [04]   | Project and caller-chosen `service_name`                         | Service tags                                       |
|  [05]   | Account, jurisdiction, and `name`                                | None: a bucket holds no tag                        |
|  [06]   | Generated token `id`, the S3 access key ID                       | Token `name`, not unique                           |
|  [07]   | `BucketName`, global or in its account namespace                 | Tags, set at create and updatable                  |
|  [08]   | `UserName`, `AccessKeyId`                                        | User tags, none on a key                           |
|  [09]   | Bucket `name`, global                                            | Bucket labels                                      |
|  [10]   | `accessId`, service account email                                | None on a key, its service account's `description` |
|  [11]   | Caller-named resource ID, account name global                    | Account tags, container `metadata`                 |
|  [12]   | `bucketId`, `bucketName` global                                  | `bucketInfo`, keys lowercased                      |
|  [13]   | `applicationKeyId`                                               | `keyName`, not unique and no lookup key            |
|  [14]   | Generated `id`                                                   | Tags, at most 50, filtered by `tag:<key>=<value>`  |
|  [15]   | `Id`, `DomainName`, its alias unique across CloudFront           | Tags, at most 50, `Comment` of 128 characters      |
|  [16]   | `Id`, `Name` unique per account                                  | `Name`, `Description`                              |
|  [17]   | Bucket name                                                      | None                                               |
|  [18]   | ARN, domain not unique                                           | Tags                                               |
|  [19]   | Instance `name`, unique in its project, held a week after delete | `settings.userLabels`                              |
|  [20]   | Instance and `name`                                              | None: its instance's labels                        |
|  [21]   | Caller-named resource ID                                         | Tags                                               |
|  [22]   | Caller-named resource ID under its cluster                       | None: its cluster's tags                           |

Idempotency and secrets:

| [INDEX] | [IDEMPOTENCY]                                                  | [SECRET_RETURN]                                                        |
| :-----: | :------------------------------------------------------------- | :--------------------------------------------------------------------- |
|  [01]   | None named                                                     | Role passwords at create, readable after where `store_passwords` holds |
|  [02]   | Names within the branch                                        | Password at create, read by `getProjectBranchRolePassword`             |
|  [03]   | None named                                                     | Connection URIs of its roles                                           |
|  [04]   | `service_name` in its project, duplicate answer unresolved     | Service URI and user passwords under `include_secrets`                 |
|  [05]   | Name in account and jurisdiction, duplicate answer unstated    | None                                                                   |
|  [06]   | None named                                                     | Token `value` at create alone, S3 secret its SHA-256                   |
|  [07]   | `ClientToken`, 36 hours after use                              | None                                                                   |
|  [08]   | `ClientToken` for the user, none for a key                     | `SecretAccessKey` at create alone                                      |
|  [09]   | Bucket `name`                                                  | None                                                                   |
|  [10]   | None named                                                     | `secret` at create alone                                               |
|  [11]   | `PUT` on its resource ID, the same body succeeding again       | Account keys on read by `StorageAccounts_ListKeys`                     |
|  [12]   | `bucketName`, global                                           | None                                                                   |
|  [13]   | None named                                                     | `applicationKey` at create alone                                       |
|  [14]   | None named                                                     | Password at create alone, a new one from `instancePasswordUpdate`      |
|  [15]   | `ClientToken`, 36 hours, its handler drawing `CallerReference` | None                                                                   |
|  [16]   | Name unique per account                                        | None                                                                   |
|  [17]   | Bucket name                                                    | None                                                                   |
|  [18]   | `ClientToken`, 36 hours                                        | None, export off                                                       |
|  [19]   | Instance `name`, a repeat answered 409                         | None                                                                   |
|  [20]   | Names in the instance                                          | User password the engine draws and sets                                |
|  [21]   | `PUT` on its resource ID, the same body succeeding again       | None                                                                   |
|  [22]   | `PUT` on its resource ID, the same body succeeding again       | Access keys on read by `Databases_ListKeys`                            |

Recovery:

| [INDEX] | [RECOVERY]                                                                                              |
| :-----: | :------------------------------------------------------------------------------------------------------ |
|  [01]   | `listProjects` by `search` on its name, then its operations, a deleted project recoverable for 7 days   |
|  [02]   | `getProjectBranchRole` and `getProjectBranchDatabase` by name                                           |
|  [03]   | `listProjectBranches` by `search`, then its annotations                                                 |
|  [04]   | `ServiceGet` by name, then its tags                                                                     |
|  [05]   | `r2-get-bucket` by name                                                                                 |
|  [06]   | `account-api-tokens-list-tokens` matched by name, an unrecorded match deleted before a new token        |
|  [07]   | `GetResourceRequestStatus` by request token, else `GetResource` by name                                 |
|  [08]   | `ListAccessKeys` of the user, an unrecorded key deleted before a new key                                |
|  [09]   | `get_bucket` by name, then its labels                                                                   |
|  [10]   | `storage.projects.hmacKeys.list` by `serviceAccountEmail`, an unrecorded key set `INACTIVE` and deleted |
|  [11]   | `GET` of its resource ID                                                                                |
|  [12]   | `b2_list_buckets` by `bucketName`, then `bucketInfo`                                                    |
|  [13]   | `b2_list_keys` matched on name, buckets, prefix, and capabilities, an unrecorded match deleted          |
|  [14]   | `instanceGetList` filtered by its ownership tag                                                         |
|  [15]   | `GetResourceRequestStatus`, else `ListDistributions` matched on alias and `Comment`                     |
|  [16]   | `ListOriginAccessControls` matched on `Name`                                                            |
|  [17]   | `GetResource` by bucket name                                                                            |
|  [18]   | `GetResourceRequestStatus`, its ARN shown in progress, else the tagging API's `GetResources` by tag     |
|  [19]   | `Get` by name, then its `userLabels`                                                                    |
|  [20]   | `Get` of database and user by name                                                                      |
|  [21]   | `GET` of its resource ID                                                                                |
|  [22]   | `GET` of its resource ID                                                                                |

Facts the CloudFront rows lean on:
- CloudFront refuses an account's first distribution until a person's support case verifies the account, as a trial on 2026-11-30 met
- S3's `public` creates certificate, validation record, origin access control, distribution, bucket policy, and host record, then waits for `Deployed`
- Its delete runs that order backward, the distribution disabled and `Deployed` first, the certificate once `InUseBy` is empty
- ACM's validation record stays for its certificate's life, since renewal checks it 45 days before expiry
- Aliases another account holds answer `CNAMEAlreadyExists`, and move by a `_<host>` TXT record and `UpdateDomainAssociation`
- Origin access control without `s3:ListBucket` answers 403 for a missing object, where R2 answers 404
- Unresolved: whether Cloud Control's create waits for `Deployed`, and whether its delete disables an enabled distribution

`[ACCEPTANCE]` stays open on every row, since no live case has run.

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

Vendor documents and SDKs were read on 2026-11-29. Each `[INDEX]` below names the row above, and `[ROW]` does in the table splitting a row across lines.

Clients:

| [INDEX] | [BOUNDARY]                               | [CLIENT]                                                                                   |
| :-----: | :--------------------------------------- | :----------------------------------------------------------------------------------------- |
|  [01]   | Provisioned, its download at bootstrap   | Assembled from `docs.doppler.com/reference` pages, OpenAPI 3.1.0 per page, no Rust SDK     |
|  [02]   | Provisioned                              | Doppler's assembled client                                                                 |
|  [03]   | Provisioned by import                    | Generated over `github/rest-api-description` `api.github.com.json`, OpenAPI 3.0.3          |
|  [04]   | Provisioned                              | GitHub's generated client, values sealed to the repository's public key by libsodium       |
|  [05]   | Bootstrap: a person converts a manifest  | GitHub's generated client, installation tokens at runtime                                  |
|  [06]   | Provisioned at its runner's registration | GitHub's generated client                                                                  |
|  [07]   | Bootstrap: a person's token              | GitHub's generated client for package versions, pulls over `ghcr.io`                       |
|  [08]   | Provisioned, its credential at bootstrap | Generated over `DigitalOcean-public.v2.yaml`, OpenAPI 3.0.0                                |
|  [09]   | Runtime: a token per pull                | `aws-sdk-ecr`, Smithy `ecr` 2015-09-21, signed by its machine's role through the SDK chain |

GitHub calls send `X-GitHub-Api-Version: 2026-03-10`, the newest version, where an unversioned call reads `2022-11-28`.

Operations:

| [INDEX] | [ROW] | [OPERATION_IDS]                                                                                                 |
| :-----: | :---: | :-------------------------------------------------------------------------------------------------------------- |
|  [01]   | [01]  | `projects-create`, `projects-get`, `projects-update`, `projects-delete`, `projects-list`, `project_tags-assign` |
|  [02]   | [01]  | `environments-create`, `configs-create`, `configs-get`, `configs-update`, `configs-delete`, `configs-list`      |
|  [03]   | [01]  | `secrets-update`, `secrets-download`                                                                            |
|  [04]   | [02]  | `service_tokens-create`, `service_tokens-list`, `service_tokens-delete`, no read or update                      |
|  [05]   | [03]  | `repos/get`, `repos/update`, `repos/get-all-topics`, `repos/replace-all-topics`                                 |
|  [06]   | [04]  | `actions/get-repo-public-key`, `actions/create-or-update-repo-secret`, `actions/get-repo-secret`                |
|  [07]   | [04]  | `actions/delete-repo-secret`, `actions/list-repo-secrets`, each with its `-environment-` form                   |
|  [08]   | [04]  | `repos/create-or-update-environment`, `repos/get-environment`, `repos/delete-an-environment`                    |
|  [09]   | [05]  | `apps/create-from-manifest`, `apps/get-authenticated`, `apps/get-by-slug`, `apps/get-repo-installation`         |
|  [10]   | [05]  | `apps/create-installation-access-token`, `apps/revoke-installation-access-token`, `apps/delete-installation`    |
|  [11]   | [06]  | `actions/create-registration-token-for-repo`, `actions/generate-runner-jitconfig-for-repo`                      |
|  [12]   | [06]  | `actions/list-self-hosted-runners-for-repo`, `actions/get-self-hosted-runner-for-repo`                          |
|  [13]   | [06]  | `actions/delete-self-hosted-runner-from-repo`, `actions/set-custom-labels-for-self-hosted-runner-for-repo`      |
|  [14]   | [07]  | None creates its token, `packages/get-package-for-organization`, `packages/delete-package-version-for-org`      |
|  [15]   | [08]  | `registries_create`, `registries_get`, `registries_delete`, `registries_list`, `registries_validate_name`       |
|  [16]   | [08]  | `registries_get_dockerCredentials`, `registries_update_subscription`, `registry_*` deprecated                   |
|  [17]   | [09]  | `GetAuthorizationToken`                                                                                         |

Lifecycle:

| [INDEX] | [LIFECYCLE]                                                                                                     |
| :-----: | :-------------------------------------------------------------------------------------------------------------- |
|  [01]   | Typed Rust: a config's environment create-only, its name fixed while `locked`, a project's name updatable       |
|  [02]   | Typed Rust: `name`, `access`, `expire_at` create-only with no update call, an expired token deleted by Doppler  |
|  [03]   | Typed Rust: `repos/update` fields, topics and custom properties by their own calls                              |
|  [04]   | Typed Rust: `encrypted_value` write-only under its `key_id`, reads holding name and times alone                 |
|  [05]   | Typed Rust: manifest `code` used once within one hour, private keys made by a person, tokens live one hour      |
|  [06]   | Typed Rust: registration token for one hour, runner `name` and labels set at registration                       |
|  [07]   | None: a personal access token (classic) with `read:packages`                                                    |
|  [08]   | Spec marks: `created_at`, storage usage, `subscription` read-only, `insights` write-only, name and region fixed |
|  [09]   | None: token valid 12 hours, never stored                                                                        |

Identity and mark:

| [INDEX] | [IDENTITY]                                                    | [MARK]                                                              |
| :-----: | :------------------------------------------------------------ | :------------------------------------------------------------------ |
|  [01]   | Project slug, config by project and name, uniqueness unstated | Project tags, at most 100 per project, names of 32 characters       |
|  [02]   | Token `slug`, `name` listed per config                        | Token `name`                                                        |
|  [03]   | Integer `id`, `node_id`, `owner/repo` changing at rename      | Topics, at most 20 of 50 characters, organization custom properties |
|  [04]   | Secret name, uppercased, never renamed                        | None                                                                |
|  [05]   | App `id`, `slug`, `client_id`, installation `id`              | None                                                                |
|  [06]   | Runner `id`, `name` listed                                    | Custom labels                                                       |
|  [07]   | Package name, version `id`                                    | None                                                                |
|  [08]   | `name`, unique across DigitalOcean                            | None: a registry holds no tag                                       |
|  [09]   | None                                                          | None                                                                |

Idempotency and secrets:

| [INDEX] | [IDEMPOTENCY]                                              | [SECRET_RETURN]                                              |
| :-----: | :--------------------------------------------------------- | :----------------------------------------------------------- |
|  [01]   | None named                                                 | Secret values on each `secrets-download`                     |
|  [02]   | None named                                                 | `key` at create alone, rotated by delete and create          |
|  [03]   | None needed: imported                                      | None                                                         |
|  [04]   | `PUT` by name, 201 at create and 204 at update             | Value never readable                                         |
|  [05]   | None: `code` used once                                     | `client_secret`, `webhook_secret`, `pem` at conversion alone |
|  [06]   | None named                                                 | Registration token and JIT config at create alone            |
|  [07]   | None                                                       | Token held by its person                                     |
|  [08]   | None named, `registries_validate_name` 409 on a taken name | Docker credential on each call, never expiring by default    |
|  [09]   | None                                                       | Fresh token on each call                                     |

Recovery:

| [INDEX] | [RECOVERY]                                                                    |
| :-----: | :---------------------------------------------------------------------------- |
|  [01]   | `projects-list` by tag, `configs-list` by project and environment             |
|  [02]   | `service_tokens-list` by name, an unrecorded match deleted before a new token |
|  [03]   | `repos/get` by `owner/repo`, by `id` after a rename                           |
|  [04]   | `actions/get-repo-secret` by name, a repeated `PUT` overwriting               |
|  [05]   | `apps/get-by-slug`, a lost `pem` replaced by a key its person generates       |
|  [06]   | `actions/list-self-hosted-runners-for-repo` by `name`, then its labels        |
|  [07]   | None: its person issues a new token                                           |
|  [08]   | `registries_get` by name                                                      |
|  [09]   | None needed: each call issues a new token                                     |

Unresolved: Doppler's name uniqueness for projects and configs and its answer to a duplicate create, the cause of a 409 from `actions/generate-runner-jitconfig-for-repo`, GHCR pulls under a fine-grained or installation token, and whether `registries_get_dockerCredentials` issues a new credential per call.

`[ACCEPTANCE]` stays open on every row, since no live case has run.

### [14.4]-[OBSERVATION_AND_INTEGRATIONS]

| [INDEX] | [KIND]              | [VENDOR]      | [OBJECT]                           |
| :-----: | :------------------ | :------------ | :--------------------------------- |
|  [01]   | Telemetry instance  | Grafana Cloud | Stack and access policy token      |
|  [02]   | Dashboard           | Grafana Cloud | Dashboard                          |
|  [03]   | Alert rule          | Grafana Cloud | Alert rule                         |
|  [04]   | Uptime probe        | Cloudflare    | Worker, cron trigger, KV namespace |
|  [05]   | Alert issue         | GitHub        | Issue                              |
|  [06]   | Payment events      | Stripe        | Event destination                  |
|  [07]   | Mail domain         | Resend        | Domain                             |
|  [08]   | Mail key            | Resend        | API key                            |
|  [09]   | Inbound events      | Resend        | Webhook                            |
|  [10]   | Mail send           | Resend        | Email                              |
|  [11]   | Push                | APNs          | Signing key a person made          |
|  [12]   | Push                | FCM           | Firebase project service account   |
|  [13]   | On-call destination | PagerDuty     | Service integration                |
|  [14]   | Model call          | OpenAI        | API key                            |
|  [15]   | Model call          | Anthropic     | API key a person made              |
|  [16]   | Model call          | Google        | Gemini API key                     |
|  [17]   | Model call          | OpenRouter    | API key                            |
|  [18]   | SMS                 | Telnyx        | Phone number and its order         |
|  [19]   | SMS                 | Telnyx        | Messaging profile                  |
|  [20]   | SMS                 | Telnyx        | 10DLC brand and campaign           |
|  [21]   | SMS                 | Telnyx        | Toll-free verification             |
|  [22]   | SMS                 | Telnyx        | Message                            |

Hosted directories, API and inference gateways, and MQTT brokers take no row, since no builder names a vendor of theirs.

Vendor documents and SDKs were read on 2026-11-29. Each `[INDEX]` below names the row above, and `[ROW]` does in the table splitting a row across lines.

Clients:

| [INDEX] | [BOUNDARY]                                  | [CLIENT]                                                                                   |
| :-----: | :------------------------------------------ | :----------------------------------------------------------------------------------------- |
|  [01]   | Provisioned                                 | Generated over `grafana.com/api/openapi.json`, OpenAPI 3.0.3, marked beta                  |
|  [02]   | Provisioned                                 | Grafana 13.3.2's `dashboard.grafana.app-v2.json` snapshot, OpenAPI 3.0.0                   |
|  [03]   | Provisioned                                 | Grafana 13.3.2's `rules.alerting.grafana.app-v1beta1.json` snapshot                        |
|  [04]   | Provisioned, KV reads and writes at runtime | Generated over `cloudflare/api-schemas` `openapi.json`, OpenAPI 3.0.3                      |
|  [05]   | Runtime: relay's installation token         | GitHub's generated client                                                                  |
|  [06]   | Provisioned, its event reads at runtime     | Generated over `stripe/openapi` `latest/openapi.spec3.json`, OpenAPI 3.0.0, v1 and v2      |
|  [07]   | Provisioned, its records into its zone      | `resend-rs` (`resend/resend-rust`), official                                               |
|  [08]   | Provisioned                                 | `resend-rs`                                                                                |
|  [09]   | Provisioned, its event replay at runtime    | `resend-rs`, its read type lacking `signing_secret`                                        |
|  [10]   | Runtime                                     | `resend-rs`, `Idempotent<T>` on sends                                                      |
|  [11]   | Bootstrap key, runtime sends                | None published: typed decode of HTTP/2 answers, community `a2` idle since 2024             |
|  [12]   | Bootstrap project and key, runtime sends    | Generated over Discovery `fcm` v1, `google-cloud-iam-admin-v1` for keys, no FCM crate      |
|  [13]   | Provisioned, `createV2Event` at runtime     | Generated over `PagerDuty/api-schema` `reference/REST/openapiv3.json`, OpenAPI 3.0.2       |
|  [14]   | Bootstrap, admin keys provisioned           | Generated over `openai/openai-openapi` `openapi.json`, OpenAPI 3.1.0                       |
|  [15]   | Bootstrap: a key a person pasted            | None: its Admin API serves an organization's admin key alone, never an individual account  |
|  [16]   | Provisioned, model calls at runtime         | `google-cloud-apikeys-v2`, model calls over Discovery `generativelanguage` v1beta          |
|  [17]   | Provisioned under a management key          | Generated over `OpenRouterTeam/typescript-sdk` `.speakeasy/in.openapi.yaml`, OpenAPI 3.1.0 |
|  [18]   | Provisioned, paid at create                 | Generated over `team-telnyx/openapi` `openapi/spec3.json`, OpenAPI 3.1.0                   |
|  [19]   | Provisioned                                 | Telnyx's generated client                                                                  |
|  [20]   | Provisioned, content a person's             | Telnyx's generated client                                                                  |
|  [21]   | Provisioned, content a person's             | Telnyx's generated client                                                                  |
|  [22]   | Runtime: relay's sends                      | Telnyx's generated client                                                                  |

Grafana's `openapi3.json` holds `/api` paths alone, where `postDashboard` and every rule-group provisioning call are deprecated for `/apis`. Cloudflare's `worker-script-upload-worker-module` and its script settings calls are deprecated for `/workers/workers`, while cron triggers stay by script name. Stripe calls send `Stripe-Version: 2026-11-18.endive`. OpenRouter's `openrouter.ai/openapi.json` answered 502 when read. None of rows [11] to [17] holds an official Rust SDK.

Operations:

| [INDEX] | [ROW] | [OPERATION_IDS]                                                                                                               |
| :-----: | :---: | :---------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | [01]  | `postInstances`, `getInstance`, `postInstance`, `deleteInstance`, `getInstances`, `getInstanceReadiness`                      |
|  [02]   | [01]  | `postAccessPolicies`, `getAccessPolicy`, `postAccessPolicy`, `deleteAccessPolicy`, `getAccessPolicies`                        |
|  [03]   | [01]  | `postTokens`, `getToken`, `postToken`, `deleteToken`, `getTokens`                                                             |
|  [04]   | [01]  | `postInstanceServiceAccounts`, `postInstanceServiceAccountTokens`, `deleteInstanceServiceAccountToken`                        |
|  [05]   | [02]  | `createDashboard`, `getDashboard`, `replaceDashboard`, `updateDashboard`, `deleteDashboard`, `listDashboard`                  |
|  [06]   | [03]  | `createAlertRule`, `getAlertRule`, `replaceAlertRule`, `updateAlertRule`, `deleteAlertRule`, `listAlertRule`                  |
|  [07]   | [04]  | `createWorker`, `getWorker`, `updateWorker`, `deleteWorker`, `listWorkers`, `createWorkerVersion`                             |
|  [08]   | [04]  | `worker-deployments-create-deployment`, `worker-cron-trigger-get-cron-triggers`                                               |
|  [09]   | [04]  | `worker-cron-trigger-update-cron-triggers`, `worker-put-script-secret`, `worker-delete-script-secret`                         |
|  [10]   | [04]  | `workers-kv-namespace-` with `create-a-namespace`, `get-a-namespace`, `rename-a-namespace`, `remove-a-namespace`              |
|  [11]   | [04]  | `workers-kv-namespace-list-namespaces`                                                                                        |
|  [12]   | [05]  | `issues/create`, `issues/get`, `issues/update`, `issues/list-for-repo`, `issues/add-labels`                                   |
|  [13]   | [05]  | `search/issues-and-pull-requests`                                                                                             |
|  [14]   | [06]  | `PostV2CoreEventDestinations`, `GetV2CoreEventDestinationsId`, `PostV2CoreEventDestinationsId`                                |
|  [15]   | [06]  | `DeleteV2CoreEventDestinationsId`, `GetV2CoreEventDestinations`, `PostV2CoreEventDestinationsIdEnable`                        |
|  [16]   | [06]  | `PostV2CoreEventDestinationsIdDisable`, `PostV2CoreEventDestinationsIdPing`, `GetV2CoreEvents`, `GetV2CoreEventsId`           |
|  [17]   | [07]  | `domains/create`, `domains/get`, `domains/update`, `domains/remove`, `domains/list`, `domains/verify`                         |
|  [18]   | [08]  | `api-keys/create`, `api-keys/update`, `api-keys/remove`, `api-keys/list`, no read by `id`                                     |
|  [19]   | [09]  | `webhooks/create`, `webhooks/get`, `webhooks/update`, `webhooks/remove`, `webhooks/list`                                      |
|  [20]   | [09]  | `webhooks/rotate-signing-secret`, `webhooks/list-events`, `webhooks/get-event`, `webhooks/replay-event`                       |
|  [21]   | [10]  | `emails/send`, `emails/send-batch`, `emails/get`, `emails/list`, `emails/update`, `emails/cancel`                             |
|  [22]   | [11]  | `POST /3/device/<token>` on `api.push.apple.com` and `api.sandbox.push.apple.com`, no key call                                |
|  [23]   | [12]  | `fcm.projects.messages.send`, `iam.projects.serviceAccounts.keys.create`, `.list`, `.delete`, `.upload`                       |
|  [24]   | [13]  | `createService`, `getService`, `updateService`, `deleteService`, `listServices`, `createV2Event`                              |
|  [25]   | [13]  | `createServiceIntegration`, `getServiceIntegration`, `updateServiceIntegration`, no delete in its spec                        |
|  [26]   | [14]  | `admin-api-keys-create`, `admin-api-keys-get`, `admin-api-keys-delete`, `admin-api-keys-list`                                 |
|  [27]   | [14]  | `create-project-service-account`, `list-project-service-accounts`, `delete-project-service-account`, `delete-project-api-key` |
|  [28]   | [15]  | None: the pasted key is read from the store, and the Admin API makes no key                                                   |
|  [29]   | [16]  | `apikeys.projects.locations.keys.` with `create`, `get`, `getKeyString`, `list`, `patch`, `delete`, `undelete`                |
|  [30]   | [17]  | `createKeys`, `getKey`, `updateKeys`, `deleteKeys`, `list`                                                                    |
|  [31]   | [18]  | `ListAvailablePhoneNumbers`, `CreateNumberOrder`, `RetrieveNumberOrder`, `ListNumberOrders`, no order delete                  |
|  [32]   | [18]  | `ListPhoneNumbers`, `RetrievePhoneNumber`, `UpdatePhoneNumber`, `UpdatePhoneNumberMessagingSettings`, `DeletePhoneNumber`     |
|  [33]   | [19]  | `CreateMessagingProfile`, `RetrieveMessagingProfile`, `ListMessagingProfiles`                                                 |
|  [34]   | [19]  | `UpdateMessagingProfile`, `DeleteMessagingProfile`                                                                            |
|  [35]   | [20]  | `CreateBrandPost`, `GetBrand`, `GetBrands`, `UpdateBrand`, `DeleteBrand`                                                      |
|  [36]   | [20]  | `PostCampaign`, `GetCampaign`, `GetCampaigns`, `UpdateCampaign`, `DeactivateCampaign`, `CreatePhoneNumberCampaign`            |
|  [37]   | [21]  | `SubmitVerificationRequest`, `GetVerificationRequest`, `ListVerificationRequests`, `UpdateVerificationRequest`                |
|  [38]   | [21]  | `DeleteVerificationRequest`, `GetVerificationStatusHistory`                                                                   |
|  [39]   | [22]  | `SendMessage`, `GetMessage`, `GetPaginatedMdrs`, `CancelMessage` of a scheduled message alone                                 |
|  [40]   | [18]  | `ListRegulatoryRequirements`, `CreateRequirementGroup`, `SubmitRequirementGroup`                                              |

Lifecycle:

| [INDEX] | [LIFECYCLE]                                                                                                        |
| :-----: | :----------------------------------------------------------------------------------------------------------------- |
|  [01]   | Typed Rust: stack `region`, `cluster`, `org`, `stackType`, policy `name`, token `accessPolicyId` create-only       |
|  [02]   | Kubernetes `ObjectMeta`: `uid`, `resourceVersion`, `generation`, `creationTimestamp` set by its server             |
|  [03]   | Typed Rust: rule `uid` set by its caller, `provenance` by its server, `AlertRuleSpec` holding no group             |
|  [04]   | Spec marks: Worker `id` and times read-only, secret bindings write-only, KV `jurisdiction` create-only             |
|  [05]   | Typed Rust: `state` and `state_reason` updatable, 410 where issues are disabled                                    |
|  [06]   | Typed Rust: `type`, `snapshot_api_version`, `event_payload`, `events_from` create-only, no `readOnly` mark         |
|  [07]   | Typed Rust: `name`, `region`, `custom_return_path` create-only, `records` computed for its zone                    |
|  [08]   | Typed Rust: `permission`, `domain_id` create-only, `name` updatable                                                |
|  [09]   | Typed Rust: every field but `id` updatable, `signing_secret` computed                                              |
|  [10]   | Typed Rust: `scheduled_at` alone updatable before its send                                                         |
|  [11]   | None by API: Key ID and Team ID, ES256 token refreshed between 20 and 60 minutes                                   |
|  [12]   | Discovery text: `projectId`, `projectNumber` immutable, `privateKeyData` in a create answer, 10 keys per account   |
|  [13]   | Spec marks: `created_at` read-only, `service`, `type`, `vendor` create-only by behavior                            |
|  [14]   | Typed Rust: `value` at create, `redacted_value` on read, admin key expiry up to one year                           |
|  [15]   | None: a key a person made, its name and status a person's                                                          |
|  [16]   | Discovery marks: `uid`, `keyString`, times output-only, `displayName`, `restrictions`, `annotations` mutable       |
|  [17]   | Typed Rust: `expires_at`, `creator_user_id`, `external` create-only, `hash` and usage computed                     |
|  [18]   | Typed Rust: a searched number alone orderable, order `pending` to `success` or `failure`, its requirement deadline |
|  [19]   | Typed Rust: every field updatable, `webhook_url` taking its status events, `v1_secret` computed                    |
|  [20]   | Typed Rust: brand reviewed by TCR, campaign `referenceId` set at create, `mock` brands for tests                   |
|  [21]   | Typed Rust: reviewed within 5 business days to 2 weeks, an update returning a refused request to review            |
|  [22]   | Typed Rust: `queued` to a `message.finalized` outcome per recipient, readable for 10 days                          |

Identity and mark:

| [INDEX] | [IDENTITY]                                                          | [MARK]                                                 |
| :-----: | :------------------------------------------------------------------ | :----------------------------------------------------- |
|  [01]   | Stack `id` and chosen `slug`, policy and token by name, org, region | Stack `labels`, at most 10                             |
|  [02]   | Chosen `metadata.name` in namespace `stacks-<id>`                   | `spec.tags`, folder annotation `grafana.app/folder`    |
|  [03]   | Chosen rule `uid`, at most 40 characters                            | Rule labels and annotations                            |
|  [04]   | Worker `id` and name, KV `id` and `title` unique per account        | Worker `tags`, at most 8, KV `title`                   |
|  [05]   | Repository `number`, global `id`                                    | Labels, a title or body marker                         |
|  [06]   | `ed_` id, names not unique, at most 16 per account                  | `metadata`, 50 keys of 40 and values of 500 characters |
|  [07]   | `id`, domain `name` refused twice with 403                          | None                                                   |
|  [08]   | `id`, names not unique                                              | `name`                                                 |
|  [09]   | `id`, endpoint URL                                                  | None                                                   |
|  [10]   | `id`                                                                | `tags`, names and values of 256 characters             |
|  [11]   | Key ID, never listed                                                | None                                                   |
|  [12]   | `projects/{projectId}`, key ID assigned by Google                   | Project `annotations`, none on a key                   |
|  [13]   | Integration `id` under its service `id`, service `name` filterable  | Service `description` and custom fields                |
|  [14]   | `id`, names not unique                                              | `name`                                                 |
|  [15]   | None held                                                           | None                                                   |
|  [16]   | Chosen `keyId`, unique per project                                  | `annotations`, `displayName` of 63 characters          |
|  [17]   | `hash`, listed by workspace or creator                              | `name`                                                 |
|  [18]   | Number `id`, E.164 number unique                                    | `tags`, `customer_reference`                           |
|  [19]   | `id`, `name` uniqueness unresolved                                  | `name`                                                 |
|  [20]   | `brandId`, campaign `referenceId` unique across campaigns           | Brand `displayName`, campaign `tag` and `referenceId`  |
|  [21]   | Request `id`, its phone number                                      | None stated                                            |
|  [22]   | Message `id`                                                        | Delivery id in its `webhook_url` query                 |

Idempotency and secrets:

| [INDEX] | [IDEMPOTENCY]                                                      | [SECRET_RETURN]                                                   |
| :-----: | :----------------------------------------------------------------- | :---------------------------------------------------------------- |
|  [01]   | `x-request-id` required, 409 on a taken name                       | Token at create alone, service-account token likewise             |
|  [02]   | `PUT` by `metadata.name`                                           | None                                                              |
|  [03]   | `PUT` by rule `uid`                                                | None                                                              |
|  [04]   | Worker name 409 with code 10040, KV title 400                      | Secret bindings write-only, rotated by a new `PUT`                |
|  [05]   | None, creates rate limited                                         | None                                                              |
|  [06]   | `Idempotency-Key` of 255 characters, 30 days in v2, 24 hours in v1 | Signing secret at create alone, rolled in its dashboard           |
|  [07]   | Domain name                                                        | None                                                              |
|  [08]   | None                                                               | `token` at create alone, rotated by delete and create             |
|  [09]   | None                                                               | `signing_secret` on create and get, rotation overlapping 24 hours |
|  [10]   | `Idempotency-Key` of 256 characters, 24 hours per endpoint         | None                                                              |
|  [11]   | None: `apns-id` names a notification, a repeat's answer unstated   | `.p8` downloaded once, a lost key revoked                         |
|  [12]   | None                                                               | Private key at create alone                                       |
|  [13]   | None in REST, `dedup_key` per routing key and open alert           | `integration_key` on each read                                    |
|  [14]   | None on keys or model calls                                        | `value` at create alone                                           |
|  [15]   | None                                                               | Never returned by API                                             |
|  [16]   | Chosen `keyId`, its conflict status unstated                       | `keyString` on each `getKeyString`                                |
|  [17]   | None                                                               | `key` at create alone                                             |
|  [18]   | None: `customer_reference` a filter, never unique                  | None                                                              |
|  [19]   | None named                                                         | `v1_secret` on every read, for v1 webhooks alone                  |
|  [20]   | Campaign `referenceId`                                             | None                                                              |
|  [21]   | None named                                                         | None                                                              |
|  [22]   | `Idempotency-Key`, 24 hours per organization, method, path, 409    | None                                                              |

Recovery:

| [INDEX] | [RECOVERY]                                                                                                 |
| :-----: | :--------------------------------------------------------------------------------------------------------- |
|  [01]   | `getInstances` by `slug` or labels, policies and tokens listed by name and region, a lost token replaced   |
|  [02]   | `getDashboard` by its name                                                                                 |
|  [03]   | `getAlertRule` by `uid`                                                                                    |
|  [04]   | `getWorker` by name, `workers-kv-namespace-list-namespaces` by title, cron triggers by script              |
|  [05]   | `issues/list-for-repo` by label and creator, else a search on its marker                                   |
|  [06]   | Replay under its key, else `GetV2CoreEventDestinations` matched on `metadata`, a lost secret replaced      |
|  [07]   | `domains/list` by name, or 403 on a repeat                                                                 |
|  [08]   | `api-keys/list` by name, an unrecorded match deleted before a new key                                      |
|  [09]   | `webhooks/list` by endpoint URL, then `webhooks/get` for its secret                                        |
|  [10]   | Replay under its key within 24 hours                                                                       |
|  [11]   | None: a person makes a new key                                                                             |
|  [12]   | `keys.list` of its account, an unrecorded key deleted before a new one                                     |
|  [13]   | `listServices` by name, integrations under `getService` by name                                            |
|  [14]   | `admin-api-keys-list` or `list-project-api-keys` by name, a lost value replaced                            |
|  [15]   | None needed: no create call                                                                                |
|  [16]   | `get` by `keyId`                                                                                           |
|  [17]   | `list` matched by name, a lost key replaced                                                                |
|  [18]   | `RetrievePhoneNumber` of its journaled number, `ListNumberOrders` by `customer_reference`, else unresolved |
|  [19]   | `ListMessagingProfiles` by `filter[name][eq]`                                                              |
|  [20]   | `GetBrands` by `displayName`, `GetCampaigns` of its brand matched on `referenceId`                         |
|  [21]   | `ListVerificationRequests` by `phone_number`                                                               |
|  [22]   | Replay under its key within 24 hours, else a status event naming its id, `GetMessage` of a known id        |

Telnyx holds SMS, since its send alone takes an idempotency key: Twilio, AWS End User Messaging, Vonage, and Plivo take none. Telnyx's API makes a key only inside its sign-up of a new account, so a person makes an existing account's key and pastes its webhook public key, which Mission Control alone shows, and its status events are Ed25519 over `{timestamp}|{json}`, a shape the relay verifies. Telnyx's API sandbox answers the same paths and bills nothing, so its case runs there, beside one billed send between numbers its plan holds. US sends off its network need a 10DLC campaign or a verified toll-free number.

Unresolved: Telnyx's messaging profile name uniqueness and its key's scope, Grafana's slug uniqueness scope and what `x-request-id` deduplicates, a `createDashboard` answer to a taken name, Resend's duplicate-domain scope and Svix tolerance, PagerDuty's service name uniqueness, and APNs' answer to a repeated `apns-id`.

`[ACCEPTANCE]` stays open on every row, since no live case has run.

### [14.5]-[GATEWAYS]

| [INDEX] | [KIND]              | [VENDOR] | [OBJECT]                |
| :-----: | :------------------ | :------- | :---------------------- |
|  [01]   | Metered usage       | Stripe   | Meter                   |
|  [02]   | Metered usage       | Stripe   | Meter event             |
|  [03]   | Over-the-air update | Mender   | Personal access token   |
|  [04]   | Over-the-air update | Mender   | Device preauthorization |
|  [05]   | Over-the-air update | Mender   | Static device group     |
|  [06]   | Over-the-air update | Mender   | Artifact                |
|  [07]   | Over-the-air update | Mender   | Deployment              |

Vendor documents and SDKs were read on 2026-11-30. Each `[INDEX]` below names the row above, and `[ROW]` does in the table splitting a row across lines.

Clients:

| [INDEX] | [BOUNDARY]                                             | [CLIENT]                                                                     |
| :-----: | :----------------------------------------------------- | :--------------------------------------------------------------------------- |
|  [01]   | Provisioned                                            | Stripe's generated client                                                    |
|  [02]   | Runtime: relay's sends                                 | Stripe's generated client, its live stream on `meter-events.stripe.com`      |
|  [03]   | Bootstrap: a person's sign-up                          | Generated over `docs.mender.io/api/openapi.yaml`, OpenAPI 3.0.1, no Rust SDK |
|  [04]   | Provisioned, accepted at its device's first request    | Mender's generated client                                                    |
|  [05]   | Provisioned                                            | Mender's generated client                                                    |
|  [06]   | Provisioned, signed by `mender-artifact` before upload | Mender's generated client                                                    |
|  [07]   | Provisioned                                            | Mender's generated client                                                    |

Mender's operation IDs hold spaces, which selection matches as spelled.

Operations:

| [INDEX] | [ROW] | [OPERATION_IDS]                                                                                                |
| :-----: | :---: | :------------------------------------------------------------------------------------------------------------- |
|  [01]   | [01]  | `PostBillingMeters`, `GetBillingMetersId`, `PostBillingMetersId`, `GetBillingMeters`, no delete                |
|  [02]   | [01]  | `PostBillingMetersIdDeactivate`, `PostBillingMetersIdReactivate`, `GetBillingMetersIdEventSummaries`           |
|  [03]   | [02]  | `PostV2BillingMeterEventSession`, `PostV2BillingMeterEventStream`, `PostV2BillingMeterEvents`                  |
|  [04]   | [02]  | `PostV2BillingMeterEventAdjustments`, no read of one event                                                     |
|  [05]   | [03]  | `Create Personal Access Token`, `List User Personal Access Tokens`, `Revoke Personal Access Token`             |
|  [06]   | [04]  | `DeviceAuth Management Preauthorize`, `DeviceAuth Management Get Device`, `DeviceAuth Management List Devices` |
|  [07]   | [04]  | `DeviceAuth Management Decommission device`, `Assign Tags`, `Get My TenantToken`                               |
|  [08]   | [05]  | `Add Devices to Group`, `Get Devices in Group`, `List Groups`, `Remove Devices from Group`, `Remove a Group`   |
|  [09]   | [06]  | `Upload Artifact`, `Show Artifact`, `Deployments V2 List Artifacts with pagination`, `Update Artifact Info`    |
|  [10]   | [06]  | `Delete Artifact`                                                                                              |
|  [11]   | [07]  | `Create Deployment for a Group of Devices`, `Show Deployment`, `Deployment Status Statistics`                  |
|  [12]   | [07]  | `Abort Deployment`, `Deployments V1 List Deployments`, no delete                                               |

Lifecycle:

| [INDEX] | [LIFECYCLE]                                                                                                                       |
| :-----: | :-------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Typed Rust: `display_name` alone updatable, `event_name`, `default_aggregation`, `customer_mapping`, `value_settings` create-only |
|  [02]   | Typed Rust: 35 days back to 5 minutes ahead, streamed in live mode alone and validated after its answer, a token of 15 minutes    |
|  [03]   | Typed Rust: `name` and `expires_in` create-only, at most a year, revoked at a plan or add-on change                               |
|  [04]   | Typed Rust: `identity_data`, `pubkey`, `tier` create-only, `preauthorized` to `accepted`                                          |
|  [05]   | Typed Rust: a group exists while it holds a device, one static group per device                                                   |
|  [06]   | Typed Rust: every field from its file but `description`, 10 GiB on the standard tier, 5 MiB and unsigned on hosted micro          |
|  [07]   | Typed Rust: every field create-only, a static group's devices fixed at creation, `noartifact` counted finished                    |

Identity and mark:

| [INDEX] | [IDENTITY]                                     | [MARK]                              |
| :-----: | :--------------------------------------------- | :---------------------------------- |
|  [01]   | `mtr_` id, `event_name` one meter's            | `display_name`, no `metadata`       |
|  [02]   | `identifier`, unique 24 hours                  | Payload keys beyond the mapped ones |
|  [03]   | `id`, `name` unique per user                   | `name`                              |
|  [04]   | Device UUID, `identity_data` unique per tenant | Inventory tags, at most 20          |
|  [05]   | Group name, unique per tenant                  | None                                |
|  [06]   | UUID `id`, name and depends unique             | `description`                       |
|  [07]   | UUID `id`, names not unique                    | `name`                              |

Idempotency and secrets:

| [INDEX] | [IDEMPOTENCY]                                          | [SECRET_RETURN]                                   |
| :-----: | :----------------------------------------------------- | :------------------------------------------------ |
|  [01]   | `Idempotency-Key`, 24 hours in v1                      | None                                              |
|  [02]   | `identifier` 24 hours, `Idempotency-Key` 30 days in v2 | Session `authentication_token` per session create |
|  [03]   | Name unique per user                                   | Token at create alone                             |
|  [04]   | Repeat answering 409 with its device                   | Tenant token on every `Get My TenantToken`        |
|  [05]   | Repeat adding nothing                                  | None                                              |
|  [06]   | Name and depends, 409 on a repeat                      | None                                              |
|  [07]   | 409 on an active deployment of the same body           | None                                              |

Recovery:

| [INDEX] | [RECOVERY]                                                                                                       |
| :-----: | :--------------------------------------------------------------------------------------------------------------- |
|  [01]   | Replay under its key, else `GetBillingMeters` matched on `event_name`, an inactive match reactivated             |
|  [02]   | `gateway-main`'s rows sent again under their `identifier`, past 24 hours an hour's summary compared per customer |
|  [03]   | List matched on `name`, an unrecorded match revoked before a new token                                           |
|  [04]   | 409 answer's device, else an inventory search by identity                                                        |
|  [05]   | `Get Devices in Group`                                                                                           |
|  [06]   | `Deployments V2 List Artifacts with pagination` by `name`, its files' checksums compared                         |
|  [07]   | `Deployments V1 List Deployments` by `search` on its name, its `artifact_name` compared                          |

Facts each row above leans on:
- Stripe maps a meter event to a customer by a `cus_` id alone, so a key's `owner` reaches a meter as its Stripe customer id
- Stripe takes one concurrent call per customer and meter, and a sandbox's 25 requests a second
- Stripe's stream serves live mode alone, at 10,000 requests a second of up to 100 events each
- Stripe validates streamed events after its answer and reports rejections as `v1.billing.meter.error_report_triggered` and `v1.billing.meter.no_meter_found`
- Stripe holds one meter per `event_name`, and a meter bills nobody until a price names it and a subscription holds that price
- Stripe keeps meters supported and points new usage billing at Metronome, a hosted product outside Connect and the Dashboard
- Mender's server is Apache-2.0, and hosted Mender serves its paths, so a device moves between forms by a `Servers` list naming old then new
- Each server of that list holds its tenant token, which Mender's client reads from 6.1.0
- Tenant tokens are hosted Mender's alone, since multi-tenancy is an Enterprise feature its open-source server lacks
- Multi-phase rollouts, dynamic groups, and acceptance by client certificate through Mender Gateway are Enterprise features on both forms
- Hosted Mender's sign-up needs a reCAPTCHA and a region chosen once, and its plans cap accepted devices
- Unresolved: whether an inactive meter keeps its `event_name`, Stripe's meters per account, and Enterprise Mender's answer to a repeated deployment body

`[ACCEPTANCE]` stays open on every row, since no live case has run.

## [15]-[GAPS]

### [15.1]-[NO_VENDOR]

Kinds whose no-vendor form is their one form:
- Compute: baseline, container, app process, daemon, sandbox
- Stores: embedded database, kept key-value, and queue and stream, which take their relational form
- Networking: service address, client certificate route, and DNS zone and record, which take no self-hosted form
- Background work: schedule, durable steps, mover
- Delivery: workflow file, release, connection drain, rollback, drift
- Data movement: data migration
- Observation: collector, error group
- Integrations: relay, and payment events, which take no self-hosted form

### [15.2]-[UNNAMED_CATEGORIES]

BRIEF categories no company names in its first year or its BRIEF row:
- Identity: authorization
- Hardening: intrusion detection and bans on machines, image scanning
- Data movement: major upgrades, since every company starts on a store's newest major
- Delivery: drift, and a self-hosted CI runner
- Networking: tunnels, whose ingress machine and Cloudflare Tunnel serve environments whose machines hold no public address
- Compute: daemons of a consumer's own, since `tend` alone serves all ten
- Integrations: notifications to an on-call destination

### [15.3]-[NO_REQUEST]

Kinds BRIEF puts inside with no SHAPE value asking for them: embedded database, region, authorization, device identity, audit log, objective, status page, route firewall, rate limit, ban decision, image scan, outbound webhook, push, SMS, model call, API gateway, inference gateway, over-the-air update, change capture, an export beyond a stream into ClickHouse, and a restore act. Members are unstated for device identity, status page, and image scan.

### [15.4]-[CONFLICTS]

- Hetzner holds no row: the owner removed it on 2026-11-25, and SHAPE's machine modules are DigitalOcean, AWS, Azure, Google, and Incus
