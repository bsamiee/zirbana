# [COVERAGE]

Inventory of what a company built from nothing in late 2026 needs of its whole backend and infrastructure, held against what `BRIEF.md`, `SHAPE.md`, `DESIGN.md`, and the phases of `STANDARD.md` section 06 give it at `HEAD` `3b056a3`. It holds ten companies of different kinds drawn from their own engineering write-ups, the categories of need those ten meet in a first year with how often each appears, what a team writes for each category today and the newest tool or standard it picks, the standing of each category in this product, each line that makes a consumer write differently or move code as a backend grows, and a drafted amendment of `BRIEF.md` and of the opening of `CLAUDE.md` in the owner's words of 2026-11-24. Write-ups were read on 2026-11-24 by 3 research agents through Exa and the GitHub API, with Tavily refusing every call over its spending limit, and versions through one GitHub GraphQL batch over 170 repositories on that day; spec lines were read at `HEAD`, and `ARCHITECTURE.md` and `STANDARD.md` line numbers are those of `HEAD`, which the uncommitted tree shifts. `backend-map.md` holds the menus of each area and is repeated nowhere here. Rows of sections 01 to 06 record facts and decide nothing. Section 04's candidate rows state what a consumer would write in the form `SHAPE.md` gives every declaration, as the directing session asked, and choose no member, field name, or phase; section 08 is drafted text that the directing session places or refuses.

Citations take these forms:
- `FILE:line` cites a spec at `HEAD`, where `SHAPE`, `DESIGN`, `BRIEF`, `ARCH`, and `STANDARD` are the files of `docs`
- Bracketed key (`[M6]`) names a row of section 09, and a version is the newest tag or release read on 2026-11-24, `pre` marking a prerelease

## [01]-[COMPANIES]

Each account takes the newest of everything a team starting today would pin, and names what the cited company runs where it differs.

### [01.1]-[MARKETPLACE]

- Is: a two-sided market where buyers pay, the platform takes a fee, and sellers are paid out [C01]
  - Payouts go through Stripe Connect or Adyen for Platforms, which hold funds and report state by webhook
- Apps and work [C02] [C03] [C04]:
  - Web API
  - Live service for chat and auctions over websockets (Whatnot runs Python beside Elixir and Phoenix)
  - Payout and statement schedules fanning out per seller (DoorDash on Cadence)
  - Payment flows that confirm by webhook
- Stores [C02] [C05]:
  - PostgreSQL with read replicas
  - Valkey (Whatnot runs 27 clusters behind Envoy)
  - OpenSearch or Vespa for search
  - Kafka once more than one consumer reads one log
  - Object storage for listings' media
- Traffic: Cloudflare with a WAF in front, a load balancer over API replicas, and websockets to the live service [C02]
- Observes [C01]:
  - Metrics per payment method, client, backend, provider, and webhook
  - Composite alerts over them ("failures > 5 and failure rate > 20% in 30 minutes")
- Ships [C06] [C07]:
  - Images to a registry
  - Manifests in a config repository
  - Argo CD and Argo Rollouts with canary analysis
  - 2,000 deploys a day at Vinted
  - Preview environments per pull request at Faire
- Grows into [C02] [C08] [C09]:
  - Second service, then 50,000 pods with proxies in front of Valkey and Kafka
  - Aurora cluster in a second region for heavy reads
  - Mesh at DoorDash
  - Vitess shards for Etsy's payments tables
- Writes today [C03]:
  - Kafka topics and ACLs in Terraform, moved to Pulumi run by Argo Workflows at DoorDash, about 100 new topics a week
  - Envoy configuration in a repository pushed to S3

### [01.2]-[TENANT_SAAS]

- Is: a product sold to companies, each a workspace, where enterprise buyers ask for SSO, SCIM, audit logs, and data residency [C10] [C11]
- Apps and work [C10] [C12]:
  - Websocket sync servers
  - Public and private GraphQL APIs
  - Task runners on Node (Linear)
  - SCIM changes arriving as webhooks
  - Periodic reconciliation between a global auth service and each region
- Stores [C10] [C13] [C14]:
  - One PostgreSQL per region with a separate pgvector database (Linear)
  - Sharded PostgreSQL growing from 1 to 96 instances (Notion)
  - Database per tenant from a pool at Retool on Neon
  - Valkey as event bus and cache
- Traffic [C10]:
  - Cloudflare Worker that asks a global auth service for a signed token and a target region
  - Worker forwards each request, websockets included, so one domain serves 2 regions
- Observes: query plan flips and connection recycling, which Clerk's dashboards missed in 2 outages of its hosted PostgreSQL [C15]
- Ships [C10]:
  - Linear exported hand-made Google Cloud resources into Terraform modules taking region as a variable
  - Linear then built staging from the same modules
- Grows into [C10] [C11]:
  - Full EU deployment (Linear)
  - EU residency for databases, data lake, search, vector, and Kafka (Notion), with a central table mapping each workspace to its region
- Writes today: Benchling keeps 625 Terraform workspaces, 180 modules, and 165,000 resources with 40 of 170 engineers on infrastructure [C16]

### [01.3]-[AI_PRODUCT]

- Is: a product whose answer comes from model calls over retrieved context, with an index of user content, embeddings, and a vector store [C17] [C18]
- Apps and work [C17] [C18] [C19] [C20]:
  - Codebase or page indexing with embeddings cached by content (Cursor, Notion)
  - Kafka consumers per edit
  - Agent runs on Temporal at 50 million actions a day (Cursor)
  - Sandboxes in microVMs (Replit)
- Stores [C18]:
  - PostgreSQL with pgvector first, then turbopuffer on object storage (Notion cut search spend 60 percent)
  - DynamoDB for previous page state
  - Object storage under every vector store
- Models [C18] [C21]:
  - Hosted APIs in a first year
  - Own GPUs follow with vLLM v0.34.0 or SGLang v0.5.23, llm-d v1.0.0 for split prefill and decode, Ray for batch embeddings
  - Notion moved embeddings to Ray on open models
- Traffic: an inference gateway in front of every model call that holds provider keys, issues its own keys, and records cost and traces [C22] [T01]
  - Langfuse's Rust gateway, LiteLLM v1.110.4, Agent Router v1.3.0, the former Envoy AI Gateway
- Observes: traces of model calls, cost per key and per model, time to first token, tokens per second [C21] [C22]
- Grows into [C18] [C19] [C20]:
  - Own GPUs for embeddings
  - Cheaper vector stores
  - Durable execution in place of a hand-written loop
  - Bring Your Own Cloud across 3 clouds (Replit)
- Writes today [C19] [C23]:
  - Terraform for GPUs and machines
  - Helm chart and an operator resource for self-hosted workers (Cursor)
  - One Terraform base workspace per environment with GPU capacity providers (Ramp)

### [01.4]-[LEDGER]

- Is: a system of record for money [C24] [C25]:
  - Double-entry ledger
  - Rails through partner banks
  - Idempotent APIs
  - Reconciliation against partner reports
  - Audit
- Apps and work [C24] [C26] [C27]:
  - Entries locked per account row or batched through a queue (Modern Treasury)
  - Money movement as Temporal workflows with an outbox enforced in types (Mercury)
  - Alerts when a balance does not clear in its expected time (Stripe Ledger)
- Stores [C24] [C28]:
  - PostgreSQL as ledger and outbox
  - Queue
  - Object storage for statements and partner files
  - TigerBeetle 0.17.9 beside PostgreSQL once one account's write rate outgrows row locks (Rafiki)
  - Analytical store for reconciliation
- Traffic [C24]:
  - Cells, each a full deployment, with a routing layer sending each customer to its cell
  - Fixed egress to partner banks
  - Mutual TLS (mTLS) to partners
- Observes: fund-flow balances past their clearing time, queue lag, lock waits [C27]
- Ships: Nix builds with rollback (Mercury), Terraform templates per database cluster synced by Flux (Brex) [C26] [C29]
- Grows into [C24] [C26] [C29]:
  - 3 machines and PostgreSQL job tables to Temporal (Mercury)
  - One deployment to cells (Modern Treasury)
  - Warm disaster recovery in a second region (Brex)
- Governance: data tied to a licence's jurisdiction, an immutable audit record, card data kept out by a processor's tokens [C25] [C27]

### [01.5]-[DEVICE_FLEET]

- Is: vehicles, drones, or sensors on long-lived connections that [C30] [C31]:
  - Stream telemetry
  - Receive commands and updates
  - Authenticate by certificate
- Apps and work [C30] [C32] [C33]:
  - Ingest server that takes websockets over mTLS and writes Kafka (Tesla's reference server, by Helm chart)
  - Flink pipelines filtering 288 TB a day down to 34 TB (Rivian)
  - Over-the-air updates with A/B partitions and rollback (Mender 5.2.0)
- Stores [C32]:
  - Kafka
  - Time series store per device (TimescaleDB 2.32.1 on PostgreSQL in the agent's pick)
  - ClickHouse or Druid across the fleet
  - Object storage for bulk sensor data
- Traffic [C31] [C34]:
  - MQTT broker (Geely runs 3 million vehicles on EMQX clusters per country)
  - QUIC with mTLS through a load balancer in passthrough (Zipline)
  - Private CA issuing a certificate per device
- Observes: connection and stream errors per device, broker clusters with alerting and audit [C30] [C34]
- Grows into [C32] [C34]:
  - Managed streaming and a warehouse to own Kafka, Flink, and Druid (Rivian)
  - Clusters split by business and by country for data-privacy rules (Geely)
- Writes today [C30] [C31]:
  - One JSON configuration and a Helm chart (Tesla)
  - Cluster file for eksctl
  - Service manifest with six load-balancer annotations
  - Certificate script (Zipline sample)

### [01.6]-[MEDIA_PIPELINE]

- Is: uploads of video or audio, normalized and transcoded into an adaptive ladder, stored, and served through a CDN with signed access [M1] [M8]
- Apps and work [M1] [M2] [M6]:
  - Upload service apart from the main app that writes a normalized MP4 and HLS in 5-second chunks (Bluesky)
  - Moderation step per upload
  - Durable workflows split into preview, clip, analysis, and packaging (Instawork on Temporal)
  - Worker pools by resource profile: I/O, GPU, and CPU with GPU
- Stores [M3] [M4]:
  - Object storage for sources and renditions
  - Relational job state
  - Analytical store over CDN, storage, and compute logs for cost per rendition (Mux)
- Traffic: more than one CDN in front of segments (Mux reads 3 sets of CDN logs), signed playback tokens [M4] [M8]
- Observes: cost per rendition, worker slot use and backlog, spot interruption rates [M4] [M6] [M7]
- Grows into [M3] [M6] [M7]:
  - 600 times its first throughput after moving packaging onto GPU workers (Instawork)
  - Fewer and larger storage nodes (Mux)
  - 70 percent of containers on spot capacity (GoPro)
- Writes today: Terraform for autoscaling groups and spot draining (GoPro), a deployment per worker pool (Instawork) [M6] [M7]

### [01.7]-[ANALYTICS_PRODUCT]

- Is: events from customer SDKs at high volume, written to a columnar store, served as dashboards, queries, alerts, and exports [A1] [A4]
- Apps and work [A1] [A4] [A6]:
  - Thin ingest endpoint apart from a processing worker behind a queue (Langfuse)
  - Capture and flag evaluation in Rust with Celery, Temporal, and Dagster behind them (PostHog)
  - One Phoenix monolith with Oban jobs (Plausible)
- Stores [A1] [A3] [A4] [A7]:
  - ClickHouse (v26.11.1) at PostHog, Langfuse, Plausible, and Sentry
  - PostgreSQL behind PgBouncer for accounts
  - Kafka or WarpStream between capture and ClickHouse, or Valkey and S3 in its place (Langfuse)
  - Object storage for raw events and replays
- Traffic [A1] [A4]:
  - Load balancer in front of a cluster
  - Latency-sensitive routes on target groups of their own (Langfuse took its prompts API p99 from 7 s to 100 ms)
- Governance: no raw IP stored (Plausible), separate US and EU clouds (PostHog, unverified) [A6]
- Grows into: PostgreSQL alone, then a queue and worker, then ClickHouse, then object storage once a hosted cache hit network limits (Langfuse) [A4]
- Writes today [A5] [A6] [A7] [A8]:
  - Compose files of 3 services (Plausible), 7 (Langfuse), 48 (PostHog hobby), and 53 (Sentry self-hosted 26.11.0)
  - Langfuse's Helm `values.yaml` holds 1,266 lines

### [01.8]-[MOBILE_BACKEND]

- Is: the server side of an iOS and Android app: accounts, a feed, media upload, push notifications, and abuse limits [B1] [B4]
- Apps and work [B4] [B6]:
  - Push service fanning out to FCM and APNs through a deduplicating queue, 4 million notifications in 6 seconds at Duolingo
  - Expo's push service with tickets and receipts, at least once
- Stores [B1] [B5]:
  - PostgreSQL first, then ScyllaDB for the read index and one SQLite database per user (Bluesky)
  - Valkey in front of batch output (Strava)
  - Object storage for media
- Traffic: a load balancer over autoscaling groups, then Caddy in front of each data server [B1] [B3]
- Governance: upload limits per account (25 videos or 10 GB a day) [M1]
- Grows into: AWS with hosted PostgreSQL, then ScyllaDB and SQLite per user, then bare metal at Vultr [B1] [M2]
  - Vultr stage: 20 shards of 300,000 users each, at a team of 15 to 20
- Writes today: one Compose file of 3 services per data server, Pulumi programs for the AWS stage [B1] [B3]

### [01.9]-[SHOP]

- Is: a catalog, carts, checkout, payments, inventory, orders, and mail, with a storefront that survives flash-sale peaks [S1] [S2]
- Apps and work [S2] [S4] [S5]:
  - One codebase deployed as server and as worker (Medusa v2.23.0)
  - Stripe webhooks at a route per provider (`/hooks/payment/stripe_stripe`)
  - Events that subscribers shape (Saleor 3.23.50)
- Stores [S2] [S3]:
  - PostgreSQL alone (Medusa)
  - Valkey for sessions, cache, event bus, workflow engine, and locks
  - Object storage for product images
  - Search engine (unverified which)
- Traffic: Shopify peaked at 284 million requests a minute at its edge in 2024 across regions on Google Cloud [S1]
- Observes: OpenTelemetry with W3C Trace Context (Saleor), dashboards across every region with automated alerts (Shopify) [S1] [S5]
- Grows into [S1] [S2]:
  - `shared` mode on one instance, split into server and worker deployments for production (Medusa)
  - Regional failover tested by evacuating whole regions (Shopify)
- Writes today: `medusa-config.ts` with modules and providers, a 7-service Compose file (Saleor platform) [S2] [S5]

### [01.10]-[DEVELOPER_PLATFORM]

- Is: a company whose product is an API: keys, versions, limits, metered usage, webhooks to customers, SDKs, and a status page [D1] [D2]
- Apps and work [D2] [D6] [D7]:
  - Edge router doing stateless authentication onto an event bus
  - Flink aggregation active in 2 regions (Stripe usage billing)
  - Outbound webhooks on PostgreSQL with an optional Valkey (Svix v2.11.1)
  - Control plane with its own PostgreSQL (Neon)
- Stores [D3] [D4] [D9]:
  - PostgreSQL
  - Valkey for token-bucket rate limits per user
  - Object storage for large payloads
  - ClickHouse for run events (Trigger.dev self-hosting)
- Traffic [D5] [D7]:
  - API gateway with keys and rate limits (unverified which)
  - Own IP blocks for mail (Resend)
  - More than 30 regions across 3 clouds with up to 15 cells per region (Neon)
- Ships [D1] [D7]:
  - 2 breaking API versions a year with an SDK per language per release (Stripe)
  - Staged rollouts watched against an SLO with a checked rollback (Neon)
- Grows into [D4] [D7] [D8]:
  - Google Cloud to own hardware in four regions (Railway)
  - Node on SES to Go on bare metal (Resend)
  - Cells inside regions (Neon)
- Writes today: a 9-service Compose file and a 2-service worker file (Trigger.dev), 4 services (Svix) [D6] [D9]

## [02]-[FIRST_YEAR]

Each row counts the companies of section 01 that meet a category in their first year, numbered as its subsections, and lists them. A mark is the reading agent's judgment from the cited account, and a row with no source in its account is marked unverified there:

| [INDEX] | [CATEGORY]              | [COUNT] | [COMPANIES]          |
| :-----: | :---------------------- | :-----: | :------------------- |
|  [01]   | Compute                 |   10    | 1 to 10              |
|  [02]   | Relational              |   10    | 1 to 10              |
|  [03]   | Queue                   |   10    | 1 to 10              |
|  [04]   | Object storage          |   10    | 1 to 10              |
|  [05]   | Private network         |   10    | 1 to 10              |
|  [06]   | DNS                     |   10    | 1 to 10              |
|  [07]   | Certificates            |   10    | 1 to 10              |
|  [08]   | Edge and CDN            |   10    | 1 to 10              |
|  [09]   | Load balancer           |   10    | 1 to 10              |
|  [10]   | Service addresses       |   10    | 1 to 10              |
|  [11]   | Secret store            |   10    | 1 to 10              |
|  [12]   | User identity provider  |   10    | 1 to 10              |
|  [13]   | Logs                    |   10    | 1 to 10              |
|  [14]   | Metrics                 |   10    | 1 to 10              |
|  [15]   | Dashboards and alerts   |   10    | 1 to 10              |
|  [16]   | Uptime                  |   10    | 1 to 10              |
|  [17]   | Error tracking          |   10    | 1 to 10              |
|  [18]   | Builds                  |   10    | 1 to 10              |
|  [19]   | Registry                |   10    | 1 to 10              |
|  [20]   | CI                      |   10    | 1 to 10              |
|  [21]   | Release and rollback    |   10    | 1 to 10              |
|  [22]   | Structure migrations    |   10    | 1 to 10              |
|  [23]   | Backups and restores    |   10    | 1 to 10              |
|  [24]   | Operator access         |   10    | 1 to 10              |
|  [25]   | Cache                   |    9    | All but 4            |
|  [26]   | Schedules               |    9    | All but 6            |
|  [27]   | Mail                    |    9    | All but 6            |
|  [28]   | OTel collector          |    7    | 1, 2, 3, 4, 5, 9, 10 |
|  [29]   | Traces                  |    7    | 1, 2, 3, 4, 7, 9, 10 |
|  [30]   | Data migrations         |    7    | 3, 4, 6, 7, 8, 9, 10 |
|  [31]   | Durable steps           |    7    | 1, 3, 4, 5, 6, 9, 10 |
|  [32]   | Outbound webhooks       |    7    | 2, 4, 5, 6, 7, 9, 10 |
|  [33]   | Replication             |    7    | 1, 2, 3, 4, 5, 8, 10 |
|  [34]   | Payments webhooks       |    7    | 1, 2, 3, 4, 7, 9, 10 |
|  [35]   | Egress                  |    6    | 1, 2, 3, 4, 6, 10    |
|  [36]   | Cost                    |    6    | 3, 5, 6, 7, 8, 10    |
|  [37]   | Inbound webhooks        |    6    | 1, 2, 3, 4, 9, 10    |
|  [38]   | Feature flags           |    6    | 1, 2, 3, 4, 5, 8     |
|  [39]   | Exports                 |    5    | 1, 2, 4, 5, 7        |
|  [40]   | Audit                   |    5    | 1, 2, 4, 5, 10       |
|  [41]   | Kept key-value          |    4    | 3, 4, 5, 9           |
|  [42]   | Search and its indexing |    4    | 1, 2, 3, 9           |
|  [43]   | Secret rotation         |    4    | 3, 4, 5, 10          |
|  [44]   | Push and SMS            |    4    | 1, 4, 5, 8           |
|  [45]   | Realtime and websockets |    4    | 2, 3, 5, 8           |
|  [46]   | Media processing        |    4    | 1, 6, 8, 9           |
|  [47]   | Analytical              |    3    | 4, 7, 10             |
|  [48]   | Preview environments    |    3    | 2, 9, 10             |
|  [49]   | Machine identity        |    2    | 4, 5                 |
|  [50]   | Region and residency    |    2    | 4, 7                 |
|  [51]   | Stream                  |    1    | 5                    |
|  [52]   | Vector                  |    1    | 3                    |
|  [53]   | Time series             |    1    | 5                    |
|  [54]   | API gateway             |    1    | 10                   |
|  [55]   | Change capture          |    1    | 3                    |
|  [56]   | Inference gateway       |    1    | 3                    |
|  [57]   | MQTT and device ingress |    1    | 5                    |
|  [58]   | Profiles                |    0    | None                 |
|  [59]   | Model serving and GPUs  |    0    | None                 |
|  [60]   | Multi-region            |    0    | None                 |

Second year, from the "grows into" lines of section 01:
- Second region or cells: 7 of 10, the most common growth step read
  - Whatnot, Linear and Notion, Brex and Modern Treasury, Geely, Shopify, Neon and Railway, PostHog unverified
- Own GPUs or model serving: 3 of 10 (Notion and Perplexity, Ramp inside a fintech, Instawork's GPU workers)
- One database outgrown into shards, a second engine, or a database per tenant: 4 of 10 (Etsy, Notion and Figma, Bluesky, Modern Treasury's cells)
- Analytical store added: 3 more beyond row [47] (Rivian's Druid, Mux's warehouse, Whatnot's analytical Aurora), so 6 of 10 by their second year

## [03]-[TODAY]

What a team writes for each category today, counted from public reference sets on 2026-11-24 [T02]:

| [INDEX] | [REFERENCE]                         | [FILES] | [FORMATS]                                                    |
| :-----: | :---------------------------------- | :-----: | :----------------------------------------------------------- |
|  [01]   | `open-telemetry/opentelemetry-demo` |   39    | YAML, JSON, TOML, env, SQL                                   |
|  [02]   | `getsentry/self-hosted`             |   14    | YAML, XML, Python, nginx, Redis conf, env, Dockerfile, shell |
|  [03]   | `supabase/supabase` `docker/`       |   29    | YAML, env, SQL, Elixir, Caddyfile, nginx, JSONC, JSON, shell |
|  [04]   | `kube-hetzner` module               |   24    | HCL, YAML                                                    |
|  [05]   | `basecamp/kamal` v2.12.0            |   12    | YAML, dotenv, shell                                          |

- Demo's 39 files:
  - 7 Compose files, 5 Collector files, 18 Grafana dashboard and provisioning files
  - One each for Prometheus, Envoy, flagd, and PostgreSQL's init
- Supabase adds 13 shell scripts for keys, upgrades, and rotation beside its 29
- One product thus keeps 14 to 40 hand-written files in 5 to 9 formats before CI, DNS, or a vendor console enter

Each category's files today, its newest self-hosted pick, hosted picks, and governing standard, versions read on 2026-11-24 [T01]:

| [INDEX] | [CATEGORY]        | [FILES_TODAY]                                                            | [STANDARD]                            |
| :-----: | :---------------- | :----------------------------------------------------------------------- | :------------------------------------ |
|  [01]   | Compute           | Compose with overlays, Kamal `deploy.yml`, `fly.toml`, Terraform, Helm   | OCI image 1.1.1                       |
|  [02]   | Relational        | Compose service, `postgresql.conf`, init SQL, CloudNativePG `Cluster`    | PostgreSQL protocol                   |
|  [03]   | Cache, kept KV    | Service with `valkey.conf`, cluster or operator YAML                     | RESP                                  |
|  [04]   | Queue, stream     | Broker configuration, topics, consumer configuration                     | Kafka protocol, AsyncAPI 3.1.0        |
|  [05]   | Object storage    | Service, `garage.toml`, S3 overlay Compose files                         | S3 API by adoption                    |
|  [06]   | Analytical        | Server XML or YAML, DDL                                                  | Iceberg spec                          |
|  [07]   | Search, vector    | Index JSON, extension SQL                                                | None                                  |
|  [08]   | Time series       | Extension SQL, scrape configuration                                      | Prometheus remote write, OTLP         |
|  [09]   | Networking        | Caddyfile or Traefik or Envoy YAML, issuers, external-dns values, ACLs   | Gateway API v1.7.0, ACME, ARI         |
|  [10]   | Private network   | Tailscale HuJSON ACL or Headscale `config.yaml`                          | WireGuard                             |
|  [11]   | Identity, secrets | `.sops.yaml`, OpenBao HCL, SPIRE HCL, CI trust JSON, realm JSON          | OIDC, SPIFFE, WebAuthn 3, SCIM 2.0    |
|  [12]   | Observation       | Collector YAML, dashboard JSON with provisioning YAML, Prometheus config | OTLP 1.11.1, spec v1.63.0             |
|  [13]   | Uptime, errors    | Monitor files, SDK keys                                                  | None                                  |
|  [14]   | Cost              | Exporter values, tags                                                    | FOCUS v1.4, v1.5 `pre`                |
|  [15]   | Delivery          | Dockerfiles, `buildkitd.toml`, workflow YAML, `atlas.hcl` or SQL         | OCI distribution 1.1.1                |
|  [16]   | Background work   | Engine Compose or Helm, schedules in code, queue SQL, console secrets    | None                                  |
|  [17]   | Webhooks          | Endpoint secrets in a console, retry code                                | Standard Webhooks v1.3.0, CloudEvents |
|  [18]   | Data movement     | `pgbackrest.conf` with a timer, restic password, connector JSON          | PostgreSQL logical replication        |
|  [19]   | Mail, push        | SPF, DKIM, and DMARC records, API keys, APNs `.p8`, FCM JSON             | DMARC RFC 9989 to 9991                |
|  [20]   | Payments          | Endpoint and signing secret in a console, pinned API version             | HMAC signing, none shared             |
|  [21]   | AI                | Service with GPU requests, CDI spec, LiteLLM `config.yaml`, gateway CRDs | Gateway API Inference Extension 1.6.2 |
|  [22]   | Governance        | `teleport.yaml` with roles, Rego, Cerbos YAML, an OpenFGA model          | OpenSSH certificates, SOC 2           |

Self-hosted picks of each category:

| [INDEX] | [CATEGORY]        | [SELF_HOSTED]                                                                     |
| :-----: | :---------------- | :-------------------------------------------------------------------------------- |
|  [01]   | Compute           | Docker 29.10.1, Compose v5.8.0, K3s v1.37.2+k3s1, Talos v1.14.7, Karpenter 1.15   |
|  [02]   | Relational        | PostgreSQL 19.0, CloudNativePG v1.30.2                                            |
|  [03]   | Cache, kept KV    | Valkey 9.2.0, FoundationDB 7.4.8, TiKV v8.5.8, SlateDB v0.18.1                    |
|  [04]   | Queue, stream     | `pgmq` v1.13.2, Kafka 4.4.0, NATS v2.15.3, AutoMQ 1.7.5                           |
|  [05]   | Object storage    | SeaweedFS 4.55, Garage v2.6.0, RustFS 1.0.6                                       |
|  [06]   | Analytical        | ClickHouse v26.11.1, DuckDB v2.0.1, Iceberg 1.12.0                                |
|  [07]   | Search, vector    | Meilisearch v1.58.0, OpenSearch 3.10.1, pgvector 0.8.7, Qdrant v1.20.2            |
|  [08]   | Time series       | TimescaleDB 2.32.1, VictoriaMetrics v1.157.0, QuestDB 10.2.0                      |
|  [09]   | Networking        | Traefik v3.8.0, Caddy v2.11.9, Envoy Gateway v1.10.0, cert-manager v1.21.3        |
|  [10]   | Private network   | Headscale v0.29.7, NetBird v0.83.2, Nebula v1.12.0                                |
|  [11]   | Identity, secrets | OpenBao v2.7.3, SPIRE v1.16.0, Zitadel v4.20.5, Keycloak 26.8.2, authentik        |
|  [12]   | Observation       | Collector v0.166.0, ClickStack 2.47.0, SigNoz v0.151.0, Grafana v13.3.2           |
|  [13]   | Uptime, errors    | Gatus v5.38.0, Uptime Kuma 2.5.12, Sentry 26.11.0                                 |
|  [14]   | Cost              | OpenCost v1.121.4                                                                 |
|  [15]   | Delivery          | BuildKit v0.35.1, Railpack v0.43.1, Zot v2.1.23, Harbor v2.16.0                   |
|  [16]   | Background work   | Temporal v1.32.2, Restate v1.8.1, DBOS 3.7.0, Hatchet v0.120.24, Absurd 0.5.1     |
|  [17]   | Webhooks          | Svix v2.11.1, Hookdeck Outpost v1.11.1                                            |
|  [18]   | Data movement     | `pgBackRest` 2.60.1, WAL-G v3.0.10, restic v0.20.0, Debezium 3.7.1, Sequin 0.14.6 |
|  [19]   | Mail, push        | Stalwart v1.2.0                                                                   |
|  [20]   | Payments          | None                                                                              |
|  [21]   | AI                | `vLLM` v0.34.0, SGLang v0.5.23, llm-d v1.0.0, NVIDIA toolkit v1.20.2, CDI v1.1.2  |
|  [22]   | Governance        | Teleport v18.11.10, step-ca v0.30.2, OPA v1.22.4, OpenFGA v1.23.0                 |

Hosted picks of each category:

| [INDEX] | [CATEGORY]        | [HOSTED]                          |
| :-----: | :---------------- | :-------------------------------- |
|  [01]   | Compute           | Fly Machines, Hetzner, EKS, GKE   |
|  [02]   | Relational        | Neon, Supabase, RDS               |
|  [03]   | Cache, kept KV    | ElastiCache, Upstash, Turso       |
|  [04]   | Queue, stream     | WarpStream, Confluent, MSK        |
|  [05]   | Object storage    | R2, S3, Tigris                    |
|  [06]   | Analytical        | ClickHouse Cloud, MotherDuck      |
|  [07]   | Search, vector    | `turbopuffer`, Algolia            |
|  [08]   | Time series       | Timescale Cloud                   |
|  [09]   | Networking        | Cloudflare, Bunny, Tailscale      |
|  [10]   | Private network   | Tailscale                         |
|  [11]   | Identity, secrets | Doppler, 1Password, Clerk, WorkOS |
|  [12]   | Observation       | Grafana Cloud, Honeycomb, Dash0   |
|  [13]   | Uptime, errors    | Checkly, Better Stack, Sentry     |
|  [14]   | Cost              | Vendor billing exports            |
|  [15]   | Delivery          | GHCR, Actions, Depot, Blacksmith  |
|  [16]   | Background work   | Temporal Cloud, Inngest           |
|  [17]   | Webhooks          | Svix, Hookdeck                    |
|  [18]   | Data movement     | Neon recovery, ClickPipes         |
|  [19]   | Mail, push        | Postmark, Resend, SES, Twilio     |
|  [20]   | Payments          | Stripe, Adyen                     |
|  [21]   | AI                | OpenRouter, Cloudflare AI Gateway |
|  [22]   | Governance        | Vanta, Drata                      |

Facts read on the day that bear on a category's member:
- Let's Encrypt issues 3 profiles, `classic`, `tlsserver`, and `shortlived` [T03]:
  - `tlsserver` gives 45-day certificates since 2026-05-13
  - 6-day certificates are generally available
  - Production defaults to 64 days on 2027-02-10
- ACME Renewal Information is RFC 9773, and ACME profiles are `draft-ietf-acme-profiles-03`, past IETF last call and no RFC yet [T03]
- Standard Webhooks v1.3.0 of 2026-11-17 adds an extensions section and endpoint verification by a `webhook-challenge` header [T01]
- Stripe's newest API version is `2026-11-18.endive`, and its event destinations send thin events, which carry no object, to EventBridge and Event Grid [T01]
- OpenTelemetry profiles are a public alpha since 2026-03-26 and stay in the 0.x `xprofile` module of OTTL v1 [T01]
- OpenTelemetry's GenAI conventions left the core repository, which deprecated `gen_ai.*` in v1.42.0, for `semantic-conventions-genai`, first released as v0.1.0 on 2026-11-21 [T01]
- Redpanda archived its source repository and publishes binaries alone from 26.3.1 [T01]
- MinIO stays archived, TGI is archived, Nixpacks is in maintenance, and Envoy AI Gateway is now Agent Router [T01]
- OTLP exporters read `OTEL_EXPORTER_OTLP_ENDPOINT`, `OTEL_EXPORTER_OTLP_PROTOCOL`, and `OTEL_EXPORTER_OTLP_HEADERS` with per-signal forms, stable in the specification [T04]
- `OTEL_SERVICE_NAME` and `OTEL_RESOURCE_ATTRIBUTES` are stable SDK variables an implementation can read with no code [T05]
- Hetzner's Terraform provider v1.70.2 of 2026-10-26 holds `hcloud_load_balancer`, `_service`, `_target`, and `_network` [T06]

## [04]-[STANDING]

Each category's standing in this product at `HEAD`, ranked as section 02 ranks it. Built means its front cell of `STANDARD.md` section 06 has landed; planned names the phase whose plan or row builds it; outside names the line that puts it outside the first build; nowhere means no line of `BRIEF.md`, `SHAPE.md`, or `DESIGN.md` states it:

| [INDEX] | [CATEGORY]             | [COUNT] | [STANDING]                     | [LINES]                                                           |
| :-----: | :--------------------- | :-----: | :----------------------------- | :---------------------------------------------------------------- |
|  [01]   | Compute                |   10    | Built on `local`, planned      | Phase [05], phase [07] S4 to S6, phase [11]; SHAPE:83, 229        |
|  [02]   | Relational             |   10    | Planned, hosted refused        | Phase [06] S1 to S7, [07] S11; DESIGN:376-458, 1680               |
|  [03]   | Queue                  |   10    | Planned                        | Phase [06] S9, [W2]; SHAPE:470-525                                |
|  [04]   | Object storage         |   10    | Planned                        | Phase [06] S8, [07] S11; SHAPE:221-224                            |
|  [05]   | Private network        |   10    | Stated, no slice joins it      | SHAPE:104-105, ARCH:96, 105; phase-07-plan S6 omits the join      |
|  [06]   | DNS                    |   10    | Planned                        | Phase [07] S12; SHAPE:341                                         |
|  [07]   | Certificates           |   10    | Planned                        | Phase [07] S12; DESIGN:320, 330                                   |
|  [08]   | Edge and CDN           |   10    | Stated as a hosted form        | DESIGN:304, 339; phase [10]                                       |
|  [09]   | Load balancer          |   10    | Refused under `'machine'`      | SHAPE:329, DESIGN:313, 587; phase [11]                            |
|  [10]   | Service addresses      |   10    | Nowhere                        | No `needs` value names another app's process                      |
|  [11]   | Secret store           |   10    | Planned                        | Phase [07] S2; SHAPE:106-108                                      |
|  [12]   | User identity provider |   10    | Outside                        | BRIEF:262 decision [52], DESIGN:237, 252, 1261                    |
|  [13]   | Logs                   |   10    | Reading planned, store outside | Phase [07] S16 `logs`; DESIGN:238, 250                            |
|  [14]   | Metrics                |   10    | Outside                        | BRIEF:262, DESIGN:238, 250-251; DESIGN:393 server statistics only |
|  [15]   | Dashboards and alerts  |   10    | Nowhere                        | No line                                                           |
|  [16]   | Uptime                 |   10    | Nowhere                        | No line                                                           |
|  [17]   | Error tracking         |   10    | Nowhere                        | No line                                                           |
|  [18]   | Builds                 |   10    | Planned                        | Phase [07] S7 to S9; SHAPE:200-214                                |
|  [19]   | Registry               |   10    | Planned                        | Phase [07] S10, phase [11]; SHAPE:112                             |
|  [20]   | CI                     |   10    | Planned                        | Phase [08]; SHAPE:730-753, 861-863                                |
|  [21]   | Release and rollback   |   10    | Release planned, rollback none | Phase [07] S13; no rollback act in SHAPE:385-395                  |
|  [22]   | Structure migrations   |   10    | Planned                        | Phase [07] S14; SHAPE:219-220                                     |
|  [23]   | Backups and restores   |   10    | Backup planned, no restore act | Phase [07] S15; SHAPE:124, 162; no restore in SHAPE:385-395       |
|  [24]   | Operator access        |   10    | Nowhere                        | No line names who may apply, connect, or read a secret            |
|  [25]   | Cache                  |    9    | Planned                        | Phase [06] S8; SHAPE:226                                          |
|  [26]   | Schedules              |    9    | Planned                        | [W2]; SHAPE:535, 539-541                                          |
|  [27]   | Mail                   |    9    | Outside by decision            | DESIGN:247, 1711 decision [481]                                   |
|  [28]   | OTel collector         |    7    | Outside                        | DESIGN:250, 1005; worker trace context SHAPE:564                  |
|  [29]   | Traces                 |    7    | Outside                        | As row [28]                                                       |
|  [30]   | Data migrations        |    7    | Nowhere                        | No run-to-completion process; `exec` alone (SHAPE:394)            |
|  [31]   | Durable steps          |    7    | Outside                        | SHAPE:549                                                         |
|  [32]   | Outbound webhooks      |    7    | Nowhere                        | No line                                                           |
|  [33]   | Replication            |    7    | Nowhere                        | DESIGN:1211 "One machine has no failover"                         |
|  [34]   | Payments webhooks      |    7    | App code                       | SHAPE:548, DESIGN:989                                             |
|  [35]   | Egress                 |    6    | Nowhere                        | No line                                                           |
|  [36]   | Cost                   |    6    | Nowhere                        | No line                                                           |
|  [37]   | Inbound webhooks       |    6    | App code                       | SHAPE:548, DESIGN:989                                             |
|  [38]   | Feature flags          |    6    | Nowhere                        | No line                                                           |
|  [39]   | Exports                |    5    | Nowhere                        | No line                                                           |
|  [40]   | Audit                  |    5    | Applies recorded alone         | ARCH:133 history of applies                                       |
|  [41]   | Kept key-value         |    4    | Planned                        | Phase [06] S8; SHAPE:226-227, DESIGN:1714                         |
|  [42]   | Search                 |    4    | Inside PostgreSQL alone        | DESIGN:246, 1674 decision [444]                                   |
|  [43]   | Secret rotation        |    4    | Nowhere                        | Generated credentials stored, none rotated (ARCH:134)             |
|  [44]   | Push and SMS           |    4    | Nowhere                        | No line                                                           |
|  [45]   | Realtime, websockets   |    4    | Unstated                       | Route reaches a port; drain of long connections unstated          |
|  [46]   | Media processing       |    4    | Worker code, no limits         | No process field for CPU, memory, or GPU                          |
|  [47]   | Analytical             |    3    | Stated, no phase               | DESIGN:231, 249; no phase of STANDARD:162-178                     |
|  [48]   | Preview environments   |    3    | Nowhere                        | Sandbox alone (SHAPE:411-414)                                     |
|  [49]   | Machine identity       |    2    | CI identity alone              | DESIGN:1154-1155                                                  |
|  [50]   | Region and residency   |    2    | Machine `region` alone         | SHAPE:100, DESIGN:1415                                            |
|  [51]   | Stream                 |    1    | Planned                        | Phase [06] S8, [W2]                                               |
|  [52]   | Vector                 |    1    | Inside PostgreSQL alone        | DESIGN:408, pgvector 0.8.7                                        |
|  [53]   | Time series            |    1    | Refused                        | DESIGN:409 TimescaleDB refused on 19                              |
|  [54]   | API gateway            |    1    | Forward auth alone             | DESIGN:321, 334                                                   |
|  [55]   | Change capture         |    1    | Nowhere                        | No line                                                           |
|  [56]   | Inference gateway      |    1    | Nowhere                        | No line                                                           |
|  [57]   | MQTT, device ingress   |    1    | Nowhere                        | Routes are HTTP host and path alone (SHAPE:336)                   |
|  [58]   | Profiles               |    0    | Nowhere                        | No line                                                           |
|  [59]   | Model serving, GPUs    |    0    | Nowhere                        | Machine values hold size and region alone                         |
|  [60]   | Multi-region           |    0    | Nowhere                        | Second year for 7 of 10                                           |

Counts by standing:
- Built: one category, compute on this computer, and no part of a backend on a machine
- Planned in a phase: 17 categories, and the private network stated with no slice that joins it
  - 3 of them in part: release with no rollback, backup with no restore, log reading with no store
- Outside the first build: 6 (identity, metrics, collector, traces, durable steps, mail), each of which 7 to 10 of the ten meet in a first year
- Nowhere, app code, or a part form alone: 35, among them the load balancer that `'machine'` refuses
  - 5 that all ten meet: service addresses, dashboards and alerts, uptime, error tracking, operator access

### [04.1]-[CANDIDATES]

Candidate forms for every category that is not planned, in the shape `SHAPE.md` gives every declaration: one request under `needs`, one field or row of an environment, or one account value. Each states what the engine would hold, the self-hosted member it would run, the hosted vendors it would reach, and the phase it would enter. Names are placeholders a decision replaces:

| [INDEX] | [CATEGORY]               | [CONSUMER_WRITES]                                                  | [PHASE]              |
| :-----: | :----------------------- | :----------------------------------------------------------------- | :------------------- |
|  [01]   | Observation, all signals | Nothing; `members` or `forms` names another store                  | New, after [07]      |
|  [02]   | Uptime                   | Nothing: each route is probed                                      | With row [01]        |
|  [03]   | Error tracking           | Nothing: exceptions travel as OTLP                                 | With row [01]        |
|  [04]   | Service addresses        | `needs: { billing: billing.processes.api }`                        | [07]                 |
|  [05]   | Load balancer            | Nothing beyond `replicas` and `place`                              | [07] owner row [165] |
|  [06]   | User identity provider   | `needs: { auth: identity() }`                                      | New                  |
|  [07]   | Operator access          | `account.people` rows naming a code host user and a role           | [09]                 |
|  [08]   | Rollback, restore        | `zirbana rollback <app>`, `zirbana restore <instance> --to <time>` | [09]                 |
|  [09]   | Mail                     | `needs: { mail: mail({ from: '<address>' }) }` under a zone        | New, integrations    |
|  [10]   | Data migrations          | Process row that runs once per release                             | [07] S13             |
|  [11]   | Durable steps            | Source of `worker` in app code                                     | New, worker track    |
|  [12]   | Outbound webhooks        | `needs: { hooks: webhooks() }`, then `send(hooks, event)`          | New, worker track    |
|  [13]   | Inbound webhooks         | `webhook(route, { verify: '<scheme>', into: <queue> })`            | New, integrations    |
|  [14]   | Payments webhooks        | `stripe` vendor value naming events and the queue they enter       | New, integrations    |
|  [15]   | Replication              | `instance(postgres, 'main', { replicas: 2 })`                      | [11]                 |
|  [16]   | Egress                   | Environment's egress machines                                      | [11]                 |
|  [17]   | Cost                     | Nothing                                                            | [09]                 |
|  [18]   | Feature flags            | `needs: { flags: flags() }` with values in `set` rows              | [10]                 |
|  [19]   | Secret rotation          | Nothing for generated credentials                                  | [10]                 |
|  [20]   | Push and SMS             | `needs: { push: push() }`, keys as `secret()`                      | New, integrations    |
|  [21]   | Preview environments     | Environment marked per pull request with an `expiring` lifetime    | [08]                 |
|  [22]   | Search, own engine       | `needs: { search: search() }`                                      | [10]                 |
|  [23]   | Analytical               | `needs: { events: clickhouse() }`, stated in DESIGN:231            | With row [01]        |
|  [24]   | Process limits, GPUs     | `cpus`, `memory`, `gpus` of a process row; a GPU machine value     | [10], [11]           |
|  [25]   | Model serving            | `needs: { model: model('<name>') }`                                | New, after [11]      |
|  [26]   | Inference gateway        | Nothing beyond row [25]                                            | With row [25]        |
|  [27]   | Change capture, exports  | Stream request whose source is a database                          | [10]                 |
|  [28]   | TCP and MQTT ingress     | `route(zone, target, { port, protocol: 'tcp' })`                   | [10]                 |
|  [29]   | Multi-region             | Second environment, or a region of one                             | New, after [11]      |
|  [30]   | Machine identity         | Nothing                                                            | [11]                 |

Self-hosted member and hosted vendors of each candidate:

| [INDEX] | [CATEGORY]               | [SELF_HOSTED]                                        | [HOSTED]                        |
| :-----: | :----------------------- | :--------------------------------------------------- | :------------------------------ |
|  [01]   | Observation, all signals | Collector v0.166.0, ClickHouse v26.11.1 or Victoria  | Grafana Cloud, Honeycomb, Dash0 |
|  [02]   | Uptime                   | Gatus v5.38.0                                        | Checkly, Better Stack           |
|  [03]   | Error tracking           | Sentry 26.11.0, or OTLP into row [01]'s store        | Sentry                          |
|  [04]   | Service addresses        | Docker network, tailnet, cluster DNS                 | None                            |
|  [05]   | Load balancer            | Traefik over the tailnet                             | `hcloud_load_balancer`          |
|  [06]   | User identity provider   | Zitadel v4.20.5, Keycloak 26.8.2, authentik          | WorkOS, Clerk, Auth0            |
|  [07]   | Operator access          | Tailnet ACL, OpenSSH certificates, step-ca v0.30.2   | Tailscale, GitHub               |
|  [08]   | Rollback, restore        | Registry, pgBackRest 2.60.1                          | Vendor recovery                 |
|  [09]   | Mail                     | Stalwart v1.2.0, Mailpit for `local`                 | Postmark, Resend, SES           |
|  [10]   | Data migrations          | App's own image                                      | None                            |
|  [11]   | Durable steps            | PostgreSQL, Absurd 0.5.1, DBOS 3.7.0                 | Temporal Cloud, Inngest         |
|  [12]   | Outbound webhooks        | Worker library on pgmq, Svix v2.11.1                 | Svix, Hookdeck Outpost          |
|  [13]   | Inbound webhooks         | Traefik with the worker library                      | Hookdeck, Svix ingest           |
|  [14]   | Payments webhooks        | None                                                 | Stripe `2026-11-18.endive`      |
|  [15]   | Replication              | PostgreSQL 19, CloudNativePG v1.30.2 under a cluster | Vendor high availability        |
|  [16]   | Egress                   | NAT on a machine                                     | Vendor NAT                      |
|  [17]   | Cost                     | OpenCost v1.121.4 under a cluster                    | Vendor billing, FOCUS v1.4      |
|  [18]   | Feature flags            | `flagd`, OpenFeature v0.9.0                          | LaunchDarkly                    |
|  [19]   | Secret rotation          | PostgreSQL roles, Valkey ACL users                   | Vendor rotation                 |
|  [20]   | Push and SMS             | `ntfy`                                               | Expo push, FCM, APNs, Twilio    |
|  [21]   | Preview environments     | Its environment's members                            | Neon branches                   |
|  [22]   | Search, own engine       | Meilisearch v1.58.0, OpenSearch 3.10.1               | Algolia                         |
|  [23]   | Analytical               | ClickHouse v26.11.1                                  | ClickHouse Cloud                |
|  [24]   | Process limits, GPUs     | NVIDIA toolkit v1.20.2, CDI v1.1.2                   | GPU machine vendors             |
|  [25]   | Model serving            | `vLLM` v0.34.0, SGLang v0.5.23                       | OpenRouter, vendors' APIs       |
|  [26]   | Inference gateway        | LiteLLM v1.110.4, Agent Router v1.3.0                | Cloudflare AI Gateway           |
|  [27]   | Change capture, exports  | Sequin 0.14.6, Debezium 3.7.1                        | ClickPipes                      |
|  [28]   | TCP and MQTT ingress     | Traefik TCP routers, EMQX 6.3.3 or NanoMQ 0.25.7     | Vendor brokers                  |
|  [29]   | Multi-region             | Its members                                          | Vendor regions                  |
|  [30]   | Machine identity         | SPIRE v1.16.0                                        | Workload identity federation    |

[ENGINE_HOLDS]:
- Observation, all signals: Collector per machine, `OTEL_*` variables per process, a store, dashboards and alerts per member
- Uptime: Probe per route and per `ready`, alert routes
- Error tracking: Grouping over the log and trace store
- Service addresses: `ZIRBANA_BILLING_URL`, `HOST`, `PORT`: container name, tailnet address, or cluster Service
- Load balancer: Routed replicas on more than one machine behind one address
- User identity provider: Issuer, client id and secret, redirect URLs from routes, SCIM and SSO per tenant
- Operator access: Tailnet policy, machine SSH users, secret store access, repository roles
- Rollback, restore: Previous release digests in history, pgBackRest point-in-time restore
- Mail: SPF, DKIM, and DMARC records in the zone, an SMTP URL and an API key
- Data migrations: One-off container ordered between structure and release
- Durable steps: Step state in the queue's database
- Outbound webhooks: Endpoints, a signing secret per endpoint, Standard Webhooks headers, retries on a queue
- Inbound webhooks: Signature check at the route, the endpoint registered at its vendor, a secret
- Payments webhooks: Endpoint made by Stripe's API, its signing secret, the pinned API version
- Replication: Streaming standbys, failover, `URL` pointing at the primary
- Egress: Fixed address for outbound calls under each scheduling choice
- Cost: Monthly cost per unit in `plan`, from vendor prices
- Feature flags: Flag service and its address
- Secret rotation: New password per share on a schedule, both valid through a release
- Push and SMS: APNs and FCM credentials, a sending address
- Preview environments: One environment per pull request, a database from a template, removal on close
- Search, own engine: Index share and a key
- Analytical: Database and user on a server
- Process limits, GPUs: Docker limits and CDI devices, cluster resource requests
- Model serving: Serving container on a GPU machine, an OpenAI-compatible URL
- Inference gateway: Keys per app, cost and traces per call
- Change capture, exports: Logical replication slot and a publication
- TCP and MQTT ingress: TCP entrypoint and a passthrough or mTLS route
- Multi-region: Routing between regions, replicas across them
- Machine identity: Identity per process for calls between processes and to vendors

Facts behind rows of that table:
- Row [01]: under decision [45] (BRIEF:255) every connection value is `ZIRBANA_` prefixed, so a prefixed endpoint makes every app wire its exporter by hand
  - OpenTelemetry SDKs read `OTEL_EXPORTER_OTLP_ENDPOINT` and `OTEL_SERVICE_NAME` with no code [T04] [T05]
- Row [01]: DESIGN:1005 states that a telemetry endpoint is derived and no row states it
  - DESIGN:238 and 1261 keep its category outside the first build
- Row [04]: SHAPE:330 and DESIGN:568 let processes on 2 machines reach each other over the private network
  - No value hands one app another app's address
- Row [05]: phase-07-plan section 03 places the spread of replicas under `'machine'` with the owner, open row [165]
- Row [09]: Stalwart needs port 25 open and an address with a sending reputation
  - Most machine vendors block both on a new account (unverified per vendor)
- Row [13]: SHAPE:548 makes a webhook a route of the app's own server that calls `send`, so each app verifies each vendor's signature itself
- Row [23]: DESIGN:231 names ClickHouse as the analytical member and DESIGN:251 as telemetry storage, and no phase of STANDARD:162-178 builds it
- Row [24]: DESIGN:529 makes limits container defaults of this product, and no process field states CPU, memory, or GPU

## [05]-[GROWTH]

Each line of `SHAPE.md` or `DESIGN.md` that makes a consumer write something new, remove or rewrite something written, or move code, when a backend grows. A declaration of a new thing (a machine row, a route for a second zone) is growth the brief accepts and stays out; a row lists a change to what was already declared, or a refusal that leaves nothing to write.

One machine to more than one, under `'machine'`:

| [INDEX] | [LINE]                    | [CONSUMER_WRITES]                                                                          | [KIND]          |
| :-----: | :------------------------ | :----------------------------------------------------------------------------------------- | :-------------- |
|  [01]   | SHAPE:324-325, DESIGN:146 | `on` of the environment, implied before and required now                                   | New field       |
|  [02]   | SHAPE:330, DESIGN:569     | `network` of `account`, since placement across machines is refused without one             | New account row |
|  [03]   | SHAPE:329, DESIGN:587     | Nothing serves: replicas of a routed process on 2 machines are refused                     | Refusal, no way |
|  [04]   | DESIGN:302                | Nothing serves: each route record points at one machine's proxy, no balancer spanning them | Refusal, no way |
|  [05]   | SHAPE:335, DESIGN:1130    | Stated move of stored data when an instance's `on` changes                                 | Stated move     |
|  [06]   | SHAPE:227                 | Second stream instance with `serves` once `kv()` shares and streams outgrow one limit      | New instance    |

Machines to a cluster:

| [INDEX] | [LINE]                     | [CONSUMER_WRITES]                                                                       | [KIND]          |
| :-----: | :------------------------- | :-------------------------------------------------------------------------------------- | :-------------- |
|  [01]   | SHAPE:331, DESIGN:148, 613 | Removes the environment's `on`, which 2 or more machines required and a cluster refuses | Removed field   |
|  [02]   | SHAPE:333-334, DESIGN:599  | `servers`, required with more than one machine and refused at an even count             | New field       |
|  [03]   | SHAPE:112, DESIGN:604, 952 | `registry` of `account`, which the shape refuses before the cluster step                | New account row |
|  [04]   | SHAPE:295, DESIGN:623      | Each `ephemeral` or `expiring` container rewritten as `stable` or moved elsewhere       | Rewritten value |
|  [05]   | SHAPE:287, DESIGN:1385     | `on` of each daemon, refused without one                                                | New field       |
|  [06]   | SHAPE:286, DESIGN:622      | Each `keep` value a workload controller cannot honor rewritten                          | Rewritten value |
|  [07]   | SHAPE:332, DESIGN:614      | Nothing, while each `on` and `place` row turns into a hard node constraint              | Meaning changes |
|  [08]   | DESIGN:1130, 1215          | Stated move of each stateful instance, since its form changes                           | Stated move     |

Self-hosted to hosted:

| [INDEX] | [LINE]                     | [CONSUMER_WRITES]                                                                      | [KIND]          |
| :-----: | :------------------------- | :------------------------------------------------------------------------------------- | :-------------- |
|  [01]   | DESIGN:1680 decision [450] | Nothing serves: relational database, cache, stream, and queue are refused under vendor | Refusal, no way |
|  [02]   | DESIGN:1714 decision [484] | Nothing serves: `kv()` is refused under vendor                                         | Refusal, no way |
|  [03]   | SHAPE:224                  | App row loses each request field a hosted form cannot honor (`versions` under R2)      | App row edited  |
|  [04]   | SHAPE:285                  | `keep` removed from each instance that turns hosted                                    | Removed field   |
|  [05]   | SHAPE:159                  | `forms` value per category once 2 vendors of a backend offer one                       | New field       |
|  [06]   | DESIGN:1130                | Stated move of stored data                                                             | Stated move     |

Development to production, and code an app holds:

| [INDEX] | [LINE]                     | [CONSUMER_WRITES]                                                                    | [KIND]          |
| :-----: | :------------------------- | :----------------------------------------------------------------------------------- | :-------------- |
|  [01]   | SHAPE:291                  | `local` container reaches an app at `host.docker.internal`, which holds nowhere else | Address differs |
|  [02]   | SHAPE:548, DESIGN:989      | Webhook's verification, parsing, and `send` in each app's server, per vendor         | App code        |
|  [03]   | DESIGN:1711 decision [481] | SMTP host, port, and credentials as `secret()` settings, and a client per app        | App code        |
|  [04]   | SHAPE:549                  | Durable steps in app code or a second product                                        | App code        |
|  [05]   | DESIGN:1005, 1261          | Exporter address per app until the telemetry category is built                       | App code        |
|  [06]   | No line                    | Another app's address as a `setting()`, which differs per environment and placement  | App code        |

Facts about those rows:
- Stated move has no shape:
  - SHAPE:335, DESIGN:1130, and DESIGN:1209 require one and refuse without it
  - DESIGN:126-127 say data moves "as section 15 states"
  - Section 15 states only that a move must be stated, with no field, act, or row a consumer writes for it
- Under `'machine'`, rows [03] and [04] of the first table leave no declaration that runs a web process on 2 machines
  - Second machine of a backend for the same app arrives only with a cluster or with a balancer outside the model
- BRIEF:180 states a move to a vendor costs "one value where both forms hold its options"
  - Decision [450] refuses a hosted form for four of the five categories an app requests in SHAPE:175-177
- Rows [04] and [05] of the cluster table and rows [03] and [04] of the hosted table edit rows that did not change in meaning
  - DESIGN:584 ("App rows are identical under both values") holds for app rows alone
- DESIGN:1215 calls machines to cluster "a data migration and no row edit", and the cluster table holds five row edits beside that migration

## [06]-[CONTRADICTIONS]

Each line of a governing file that a fact above makes false or incomplete, with that fact:

| [INDEX] | [LINE]                     | [LINE_SAYS]                                    |
| :-----: | :------------------------- | :--------------------------------------------- |
|  [01]   | BRIEF:180                  | Move a part to a vendor: "One value"           |
|  [02]   | BRIEF:262 decision [52]    | Identity and telemetry outside the first build |
|  [03]   | DESIGN:126-127             | Data moved "as section 15 states"              |
|  [04]   | BRIEF:255 decision [45]    | Every connection value under `ZIRBANA_`        |
|  [05]   | ARCH:105                   | Baseline holds "the private network join"      |
|  [06]   | DESIGN:231                 | ClickHouse is the analytical default           |
|  [07]   | DESIGN:1711 decision [481] | Email in no category                           |
|  [08]   | SHAPE:548                  | Webhook is a route of the app's own server     |
|  [09]   | BRIEF:201                  | "OTLP and no second telemetry protocol"        |

Fact against each line:

| [INDEX] | [FACT]                                                                                         |
| :-----: | :--------------------------------------------------------------------------------------------- |
|  [01]   | Decision [450] refuses hosted relational, cache, stream, and queue, and [484] `kv()`           |
|  [02]   | All ten companies need an identity provider, logs, metrics, dashboards, and alerts in year one |
|  [03]   | Section 15 states no form of a move                                                            |
|  [04]   | OTel SDKs read `OTEL_EXPORTER_OTLP_ENDPOINT` and `OTEL_SERVICE_NAME` with no code [T04] [T05]  |
|  [05]   | Phase-07-plan section 03 S6 lists Docker, Git, the engine, `tend`, and daemons, and no join    |
|  [06]   | No phase of STANDARD:162-178 builds it, nor SQLite or DuckDB of DESIGN:229-230                 |
|  [07]   | 9 of 10 send mail in year one, and each zone needs SPF, DKIM, and DMARC records [T01]          |
|  [08]   | 6 of 10 take inbound webhooks and 7 of 10 payment events, each verifying a vendor's signature  |
|  [09]   | OTel profiles stay alpha [T01], so a profiles signal has no stable OTLP form yet               |

`research/backend-map.md` rows that a newer release replaced, for the directing session's reading: Standard Webhooks v1.0.2 at line 662 is v1.3.0, Collector 0.165.0 at line 1122 is v0.166.0, ClickHouse 26.10 at line 1108 is v26.11.1, and Redpanda's license question at line 1209 is answered by its archived repository and binary-only releases [T01].

## [07]-[UNVERIFIED]

- Unverified: which identity provider, secret store, and machine identity any of the ten runs
  - No write-up read names one, and company security pages would settle it
- Unverified: PostHog's separate US and EU clouds; PostHog's region documentation settles it
- Unverified: a time series store at Tesla, Rivian, or Samsara; none of their posts names one
- Unverified: the API gateway and status page products of any developer platform read
- Unverified: a shop's search and tax providers; Medusa's tax module docs and a named shop's post settle them
- Unverified: whether Stripe's thin events reach a plain webhook endpoint for every event type; Stripe's event destinations docs settle it
- Unverified: TimescaleDB 2.32.1 installs on PostgreSQL 19.0, against DESIGN:409; its release notes and a `CREATE EXTENSION` on the member image settle it
- Unverified: stable HAProxy's newest release, kept on `git.haproxy.org`; GlitchTip's newest release, kept on GitLab
- Unverified: GenAI convention stability markers at v0.1.0; that tag's YAML settles it
- Unverified: which machine vendors open port 25 for a new account; each vendor's mail policy page settles it
- Unverified: secondary readings stand behind:
  - Airbnb's idempotency [C01], Brex's disaster recovery [C29], Linear's turbopuffer read path
  - Plausible's internals [A6], and Resend's move off SES [D5]
- Unverified: first-year marks of section 02 are each agent's judgment from the cited facts
  - Rows with no source in their account are a judgment alone

## [08]-[AMENDMENT]

Drafted text for the directing session, in the owner's words of 2026-11-24 where they sharpen a line. Every existing line stays unless a replacement below names it.

### [08.1]-[BRIEF_PRODUCT]

Replaces BRIEF:7:

```markdown
The product is a software development kit for the whole backend and infrastructure of a company built from nothing: its machines, networks, stores, apps, background work, delivery, observation, and the vendor integrations between them. A project imports it in its own language and declares machines, containers, backend parts (a database, object storage, a cache, an analytical store, a reverse proxy, a telemetry pipeline), apps, background processes, and background work as short values in code. An engine this product includes makes real systems match those declarations and keeps them matched, from one machine to a cluster and from self-hosted to hosted, with no code moved.
```

Follows BRIEF:9:

```markdown
The owner's purpose, in the owner's words: "an entire backend/infrastructure/full thing of a new company, being made root up, if they have this should be so clean, extendable, and simple", where "easily growing/adding machines, stores, cluster vs not none of that should matter, we handle all the logic/etc in our engine", so that a company has one definition "instead of dozens of sources, mixed files configs/per supplier/source headaches".
```

### [08.2]-[BRIEF_AUDIENCE]

Precedes BRIEF:27:

```markdown
- Companies built from nothing on the newest stack, from a team of three to fifty, which hold their whole backend and infrastructure in one definition, and a fast-growing or large company that rebuilds onto it
```

### [08.3]-[BRIEF_PROBLEMS]

Follow row [10] of BRIEF:47:

```markdown
|  [11]   | Observation by hand        | Collector YAML, dashboard JSON, alert rules, and an agent per vendor, kept per project      |
|  [12]   | Growth moves code          | A second machine, a cluster, a region, or a vendor's form rewrites rows and app code        |
|  [13]   | Integrations per supplier  | Webhooks, mail, push, payments, and models each take a console, keys, and code in each app |
```

Follows BRIEF:49:

```markdown
`research/coverage.md` measures these problems in ten companies of different kinds: one product keeps 14 to 40 hand-written files in 5 to 9 formats before CI, DNS, or a vendor console enter, and 7 of the ten add a second region or cells by their second year.
```

### [08.4]-[BRIEF_GOALS]

Follow BRIEF:62:

```markdown
- Whole backend, one definition: each category that a company built from nothing meets in its first year has a request or a value, a default member, and a form for each place
- Growth without moved code: one machine, several, a cluster, another region, or a vendor's form changes environment rows alone, and no app row, app code, or test changes
- No second paradigm: observation, routes, webhooks, mail, and every integration are values of the same definition, and no consumer writes YAML, JSON, or a console setting for one
- Ten companies as the test of a design: a shape is held against the ten companies of `research/coverage.md`, and one that makes any of them move code as it grows, or keep a second file, is refused
```

### [08.5]-[BRIEF_KINDS]

Follow BRIEF:112:

```markdown
- An app reaches every part, every other app's process, and its environment's telemetry by a key of its declaration, and the engine holds the address behind that key under every `scheduling` and `hosting` value
- A field valid under one `scheduling` or `hosting` value and refused under the other is a gap of a form, which the product closes, and never a rewrite left to a consumer
- A move of stored data is a declared value with its own shape, and a plan carries it out
```

### [08.6]-[BRIEF_SCOPE]

Follow BRIEF:165:

```markdown
- Every category a company built from nothing meets in its first year, ranked in `research/coverage.md`: compute, stores, networking with service addresses and balancing across machines, identity and secrets, observation with its dashboards, alerts, uptime, and errors, delivery with rollback and restore, background work with durable steps and webhooks both ways, data movement, and mail, push, payments, and models as categories or vendor modules
- Regions, and machines with GPUs, after the cluster step
```

### [08.7]-[BRIEF_SUCCESS]

Follow row [11] of BRIEF:188:

```markdown
|  [12]   | Grow to several machines              | One machine row, and no other row changes                                     |
|  [13]   | Grow to a cluster                     | One word, and a stated move of stored data                                    |
|  [14]   | Observe the whole backend             | No row: every app, part, and machine reports, with dashboards and alerts made |
|  [15]   | Reach another app                     | One key under `needs`                                                         |
|  [16]   | Receive or send a webhook             | One value naming its vendor or its subscribers                                |
|  [17]   | Send mail from a domain               | One request, with its records written into the zone                           |
|  [18]   | Add a region                          | One environment or one value, and a stated move of stored data                |
```

### [08.8]-[BRIEF_DECISIONS]

Follow row [68] of BRIEF:278:

```markdown
|  [69]   | The product is the whole backend and infrastructure of a company built from nothing, and ten companies of different kinds are the test of each design | Owner, 2026-11-24: "an entire backend/infrastructure/full thing of a new company, being made root up" |
|  [70]   | Growth from one machine to several, to a cluster, to another region, or to a vendor's form moves no code, and a refusal that forces one is a gap of a form | Owner, 2026-11-24: "cluster vs not none of that should matter" |
|  [71]   | Replaces decision [52]: telemetry and identity are categories inside the product, observation built with the first machine, and no consumer writes a collector, dashboard, or alert file | Owner, 2026-11-24: "observations? dashboards? integrations for managing all of that headache, otel/similar" |
|  [72]   | Webhooks in and out, mail, push, and payment events are integrations of the product, each one value, and no app verifies or retries one by hand | Owner, 2026-11-24: "workers, connections/transport, webhooks, etc so easy to add/set" |
```

Follows row [33] of BRIEF:336:

```markdown
|  [34]   | `research/coverage.md`              | What ten companies built from nothing need of a whole backend, against this product                     | Reference, 2026-11-24       |
```

Rows below it renumber by one

### [08.9]-[CLAUDE_OPENING]

Replaces line 3 of `CLAUDE.md`:

```markdown
Zirbana is a software development kit for the whole backend and infrastructure of a company built from nothing, with a Rust engine: one definition grows from one machine to a cluster, to more regions, and from self-hosted to hosted with no code moved. `docs/BRIEF.md` governs every other file, and `docs/STANDARD.md` governs every line of Rust and the order of work.
```

## [09]-[SOURCES]

Companies of section 01.1 to 01.5, read by the first agent, with each post's date:
- [C01]: Airbnb, "Pay as a local", 2026-01-12, `https://medium.com/airbnb-engineering/pay-as-a-local-bef469b72f32`; idempotency read through `https://news.alvaroduran.com/p/exactly-once-payments-at-airbnb`, 2024-08-14
- [C02]: Whatnot, largest live shopping stream, 2026-02-24, `https://www.whatnot.com/engineering/scaling-whatnot-behind-the-largest-live-shopping-stream-in-us-history`
- [C03]: DoorDash, Kafka self-serve, 2024-08-13, `https://careersatdoordash.com/blog/doordash-engineers-with-kafka-self-serve/`
- [C04]: DoorDash, 2024 intern projects on Cadence statements, 2024-10-10, `https://careersatdoordash.com/blog/part-2-doordash-2024-summer-intern-projects/`
- [C05]: Vinted, Elasticsearch to Vespa, 2024-09-05, `https://vinted.engineering/2024/09/05/goodbye-elasticsearch-hello-vespa/`
- [C06]: Vinted, deployment velocity with Kubernetes, 2024-04-12, `https://speakerdeck.com/apsega/increased-velocity-of-code-deployments-with-kubernetes`
- [C07]: Faire preview environments, 2024-08-22, `https://www.crafting.dev/post/faire-case-study`
- [C08]: DoorDash, service mesh, 2025-06-18, `https://careersatdoordash.com/blog/inside-doordashs-service-mesh-journey-part-1-migration-at-scale/`
- [C09]: Etsy, sharding to Vitess, 2026-03-19, `https://www.etsy.com/codeascraft/migrating-etsyas-database-sharding-to-vitess`
- [C10]: Linear, multi-region, 2024-05-23, `https://linear.app/now/how-we-built-multi-region-support-for-linear`
- [C11]: Notion, multi-region data systems, 2026-04-09, `https://www.notion.com/blog/enabling-multi-region-data-systems-at-notion`
- [C12]: WorkOS SSO and SCIM, a practitioner reading, 2026-08-22, `https://quidproquo.cc/posts/tech/2026-08-22-workos-enterprise-auth-en/`
- [C13]: Notion, data lake, 2024-07-01, `https://www.notion.com/blog/building-and-scaling-notions-data-lake`
- [C14]: Retool on Neon, 2024-03-29, `https://neon.com/blog/how-retool-uses-retool-and-the-neon-api-to-manage-300k-postgres-databases`
- [C15]: Clerk postmortems, 2025-09-18 and 2026-03-10, `https://clerk.com/blog/2026-03-10-service-outage-postmortem`
- [C16]: Benchling, Terraform at scale, 2025-03-04, `https://benchling.engineering/how-we-run-terraform-at-scale-da7bb75dc394`
- [C17]: Cursor, codebase indexing, 2026-01-27, `https://cursor.com/blog/secure-codebase-indexing`
- [C18]: Notion, 2 years of vector search, 2026-02-19, `https://www.notion.com/blog/two-years-of-vector-search-at-notion`
- [C19]: Cursor, cloud agent lessons, 2026-06-02, `https://cursor.com/blog/cloud-agent-lessons`
- [C20]: Replit, sandbox engine on microVMs, 2026-11-04, `https://frontier.replit.com/sandbox-engine-microvms-part-1/`
- [C21]: Perplexity, embeddings on GPUs, 2026-09-04, `https://www.perplexity.ai/hub/blog/fast-embeddings-on-gpus`
- [C22]: Langfuse, AI gateway, 2026-11-11, `https://langfuse.com/blog/2026-11-11-building-the-langfuse-ai-gateway`
- [C23]: Ramp, GPU workloads on ECS, 2026-09-21, `https://aws.amazon.com/blogs/containers/how-ramp-runs-gpu-ai-workloads-at-scale-with-ecs-managed-instances/`
- [C24]: Modern Treasury, ledgers for high throughput, 2024-01-25, `https://www.moderntreasury.com/journal/behind-the-scenes-how-we-built-ledgers-for-high-throughput`
- [C25]: Modern Treasury, ledgering and licence compliance, 2025-04-22, `https://www.moderntreasury.com/journal/how-strong-ledgering-simplifies-mtl-compliance`
- [C26]: Mercury, a couple million lines of Haskell, 2026-03-30, `https://blog.haskell.org/a-couple-million-lines-of-haskell/`
- [C27]: Stripe, Ledger, 2024-02-16, `https://stripe.com/en-hu/blog/ledger-stripe-system-for-tracking-and-validating-money-movement`
- [C28]: Rafiki with TigerBeetle, 2024-12-17, `https://www.interledger.org/blog/rafiki-tigerbeetle-integration/`
- [C29]: Brex database disaster recovery, talk notes, 2025-11-30, `https://prodsens.live/2025/11/30/brex-database-disaster-recovery/`
- [C30]: Tesla fleet-telemetry v0.10.0, `https://github.com/teslamotors/fleet-telemetry`
- [C31]: Zipline mTLS over QUIC, 2026-11-03, `https://aws.amazon.com/blogs/networking-and-content-delivery/securing-autonomous-fleet-communications-at-scale-with-mtls-over-quic-using-network-load-balancer-passthrough/`
- [C32]: Rivian telemetry streaming, 2026-01-16, `https://www.kai-waehner.de/blog/2026/01/16/shift-left-in-automotive-real-time-intelligence-from-vehicle-telemetry-with-data-streaming-at-rivian/`
- [C33]: Mender at Siemens Rail, 2025-09-08, `https://mender.io/resources/case-studies/siemens-rail-case-study`
- [C34]: Geely on EMQX, 2026-04-03, `https://www.emqx.com/zh/blog/emqx-intelligent-connected-data-hub-3-million-vehicles`

Companies of section 01.6 to 01.10, read by the second agent:
- [M1]: Bluesky, video, 2024-09-11, `https://www.bsky.social/about/blog/09-11-2024-video`
- [M2]: Bluesky video talk, posted 2026-02-24, `https://atprotocommunity.leaflet.pub/3mfkyppmxls2t`
- [M3]: Mux, 22-day storage bug, 2026-03-02, `https://www.mux.com/blog/22-day-storage-bug`
- [M4]: Mux, cost of one rendition, 2026-08-24, `https://www.mux.com/blog/it-s-one-rendition-what-could-it-cost`
- [M6]: Instawork, scaling Temporal by 600x, 2026-06-30, `https://engineering.instawork.com/scaling-temporal-by-600x-rewriting-our-monolithic-video-pipeline-c7d0a8a1af06`
- [M7]: GoPro transcoding on spot, 2024-05-30, `https://aws.amazon.com/blogs/media/how-gopro-optimized-its-media-transcoding-pipeline-at-scale-with-amazon-ec2-spot-instances/`
- [M8]: Cloudflare Stream, securing a stream, undated, `https://developers.cloudflare.com/stream/viewing-videos/securing-your-stream/`
- [A1]: PostHog, how PostHog works, undated, `https://posthog.com/docs/how-posthog-works`
- [A3]: WarpStream naming PostHog, 2024-09-09, `https://www.warpstream.com/blog/warpstream-is-dead-long-live-warpstream`
- [A4]: Langfuse v3 infrastructure, December 2024, `https://langfuse.com/blog/2024-12-langfuse-v3-infrastructure-evolution`
- [A5]: Langfuse `docker-compose.yml` and chart `values.yaml`, read 2026-11-24, `https://github.com/langfuse/langfuse-k8s`
- [A6]: Plausible's build, an outside reading, 2026-08-05, `https://flaviocopes.com/how-plausible-analytics-is-built/`
- [A7]: Sentry, ClickHouse 62x, 2025-03-24, `https://blog.sentry.io/how-sentry-queries-unstructured-data-in-clickhouse-62x-faster/`
- [A8]: PostHog `docker-compose.hobby.yml`, read 2026-11-24, `https://github.com/PostHog/posthog`
- [B1]: Pragmatic Engineer, building Bluesky, 2024-04-23, `https://newsletter.pragmaticengineer.com/p/bluesky`
- [B3]: Bluesky PDS `compose.yaml`, read 2026-11-24, `https://github.com/bluesky-social/pds`
- [B4]: InfoQ, Duolingo's Super Bowl push, 2024-04-10, `https://www.infoq.com/news/2024/04/qcon-london-duolingo-super-bowl/`
- [B5]: Strava, Rain, 2025-01-24, `https://medium.com/strava-engineering/rain-a-key-value-store-for-stravas-scale-7f580f5b4848`
- [B6]: Expo push service, undated, `https://docs.expo.dev/push-notifications/sending-notifications/`
- [S1]: Shopify, BFCM readiness 2025, 2025-11-20, `https://shopify.engineering/bfcm-readiness-2025`
- [S2]: Medusa, deployment guide, undated, `https://docs.medusajs.com/learn/deployment/general`
- [S3]: Medusa, architecture, undated, `https://docs.medusajs.com/learn/introduction/architecture`
- [S4]: Medusa, Stripe module provider, undated, `https://docs.medusajs.com/resources/commerce-modules/payment/payment-provider/stripe`
- [S5]: Saleor, architecture, undated, `https://docs.saleor.io/overview/architecture`
- [D1]: Stripe, API release process, 2024-10-01, `https://stripe.com/blog/introducing-stripes-new-api-release-process`
- [D2]: Stripe, usage-based billing, 2025-01-28, `https://stripe.com/blog/how-we-built-it-usage-based-billing`
- [D3]: Stripe, rate limiters, 2017-03-30, `https://stripe.com/blog/rate-limiters`
- [D4]: Resend, email API to Go, about November 2026, `https://resend.com/blog/migrating-our-email-api-to-go`
- [D5]: Resend leaving SES, a podcast summary, 2026-11-10, `https://www.thepodcastsummary.com/episodes/bdIoODXsu8k/amazon-ses-hidden-costs-bare-metal-email.html`
- [D6]: Svix `server/docker-compose.yml`, read 2026-11-24, `https://github.com/svix/svix-webhooks`
- [D7]: Neon, reliability, 2026-09-30, `https://neon.com/blog/how-we-systematically-improved-our-reliability`
- [D8]: Railway, own data center, 2025-01-17, `https://blog.railway.com/p/data-center-build-part-one`
- [D9]: Trigger.dev, self-hosting with Docker, undated, `https://trigger.dev/docs/self-hosting/docker`

Categories and versions, read by the third agent and by this file's author:
- [T01]: GitHub GraphQL batch over 170 repositories, 2026-11-24, with release pages at `https://github.com/<repo>/releases/tag/<tag>`
  - Stripe API version from `stripe/openapi` v2602 and `stripe-node` v23.2.0 `src/apiVersion.ts`
  - Standard Webhooks at `https://github.com/standard-webhooks/standard-webhooks`
- [T02]: Trees of `open-telemetry/opentelemetry-demo`, `getsentry/self-hosted`, `supabase/supabase` `docker/`, `kube-hetzner/terraform-hcloud-kube-hetzner`, and `basecamp/kamal` v2.12.0, read through the GitHub API on 2026-11-24
- [T03]: Let's Encrypt, 64-day certificates, 2026-10-07, `https://letsencrypt.org/2026/10/07/64-day-certs`; ACME profiles draft, `https://datatracker.ietf.org/doc/html/draft-ietf-acme-profiles-03`
- [T04]: OpenTelemetry OTLP exporter configuration, stable, `https://opentelemetry.io/docs/specs/otel/protocol/exporter/`
- [T05]: OpenTelemetry SDK environment variables, `https://opentelemetry.io/docs/specs/otel/configuration/sdk-environment-variables/`
- [T06]: Terraform registry, `hetznercloud/hcloud` v1.70.2, 2026-10-26, `https://registry.terraform.io/providers/hetznercloud/hcloud/latest`
