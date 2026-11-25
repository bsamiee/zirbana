BASE: `400054544330db36ffe45f580598329dd5c465bb`  
MODE: `draft · adversary`  
REVIEWER: Sol

## 01 — Verdict

**`overturn` parts of the design, not the product.**

The repository's [open-questions.md](docs/research/behind/open-questions.md) contains **26 questions**, including the final question about mail. All are answered below.

I read the owner's product ambition and definition of depth first. My principal conclusion is that Zirbana should simplify what a company declares without simplifying away the capabilities of the systems it operates.

Five decisions particularly affect the entire product:

- Placement, replication, and hosting belong to the environment, not application definitions.
- Moving data is an engine operation derived from desired state, not a consumer-maintained migration.
- PostgreSQL-backed transactional work and disk-backed replayable streams deserve different implementations.
- Release, recovery, and reconciliation require durable engine records.
- Dependency restrictions must accommodate established upstream capabilities rather than cause Zirbana to reimplement them.

The highest-harm findings concern data movement, independent restoration, stream retention, identity portability, and release recovery.

## 02 — Shape

### [01] Remove `account` and the proposed `vendors` list

**F01 · reduction · coupling — open-questions.md:11**

```typescript
backend('tally', {
  network: tailscale.tailnet(),
  forms: [cloudflare.r2(), resend.mail()],
  apps: [web, api],
  environments: [production],
});
```

The engine derives the repository from Git, DNS from environment zones, registry from artifact storage, and initial state storage from a compatible object-storage form. A hosted secret store is itself a form, such as `doppler.project()`.

The account structure repeats facts and incorrectly groups resources with different scopes. A vendors list has the same problem: using a vendor establishes no relationship between its services.

One indispensable engine detail is a **persistent state locator outside the state store itself**. Changing the object-storage form must not make the engine forget that its previous state exists.

Cost: no additional service beyond the selected forms. Verify with two backends sharing one vendor account, followed by a state-store move.

### [02] Use `place` alone

**F02 · reduction · self-contradiction — open-questions.md:12**

```typescript
place(api.processes.web, { on: [east, west] })
place(database, { on: storage })
```

Delete `on` from environments, instances, containers, and daemons. `on` remains a property of a placement.

The engine derives unconstrained placement from capacity, resource reservations, existing placement, and failure domains. It records placements so an engine upgrade alone does not shuffle a backend.

A daemon naturally runs on each eligible host; an ordinary app process does not acquire another replica merely because hardware appears.

Cost: no new service. Verify placement stability through the sequence one machine → three machines → cluster → removal of one machine.

### [03] Remove `hosting`; use `forms`

**F03 · reduction · coupling — open-questions.md:13**

```typescript
forms: [neon.postgres(), cloudflare.r2()]
```

Backend forms are defaults; environments override those defaults. A named instance can take its own hosted placement:

```typescript
place(billing, { on: neon.postgres() })
```

`hosting: 'vendor'` has insufficient information to choose between vendors, and it incorrectly implies that every category should move together.

The engine resolves each category or instance independently without changing application code. An unavailable hosted form is a missing implementation, not a reason to invent a second declaration model.

Cost: vendor-specific. The plan must distinguish the cost and capabilities of each selected independent form. Verify that moving billing leaves the directory and other databases untouched.

### [04] Move `replicas` into placement

**F04 · structure · naive-scope — open-questions.md:14, DESIGN.md [527]**

```typescript
place(api.processes.web, { replicas: 3 })
```

An unstated count is **one** for an ordinary process. A list of machines describes eligibility, not an implicit replica count. A daemon has its own per-host semantics.

The earlier one-per-placed-machine rule conflates hardware placement with scaling. A media pipeline, for example, might add four GPU machines without wanting four extra copies of its public API.

The engine spreads explicitly requested replicas across eligible failure domains under both Docker and K3s.

Cost: one additional process per requested replica, not an unexpected charge for adding capacity. Verify identical total replica counts and placement constraints under both scheduling forms.

### [05] A cluster requires only `scheduling: 'cluster'`

**F05 · reduction · missing-join — open-questions.md:15**

Derive the control plane, node roles, registry distribution, storage bindings, and network.

K3s already provides an [embedded registry mirror](https://docs.k3s.io/installation/registry-mirror). Use it rather than requiring the consumer to provision a registry. Retain release artifacts independently in durable object storage.

The control plane uses one server for small deployments and three appropriately located servers for HA. Two control-plane members do not tolerate a member failure.

A cluster does not automatically make a single PostgreSQL volume highly available. Storage replication and backup remain independent decisions.

Cost: no separate registry server; sufficient CPU, memory, and durable artifact storage are still required. Verify recovery after losing every node holding an image.

### [06] Derive stored-data movement entirely

**F06 · decision · missing-join — open-questions.md:16, BRIEF.md:127**

No `moves` list, dated migration declaration, or migration file.

The changed placement, member, or version is the specification. The engine determines the appropriate procedure and records the source, target, verification status, and cutover progress internally.

For PostgreSQL 19, select physical replication, logical replication, or verified export/import according to compatibility. Use native schema reconciliation and upgrade tools rather than consumer-written migration files.

The latest PostgreSQL supports refreshing subscribed sequences, but logical replication still does not continuously replicate sequences, DDL, or large objects. [PostgreSQL 19 restrictions](https://www.postgresql.org/docs/19/logical-replication-restrictions.html).

The engine must account for these differences rather than advertise a universal replication procedure.

A maintenance window can express a company's operational requirement. It is not a migration instruction. An explicitly requested destructive transformation names the intended loss, not the transfer algorithm.

Cost: temporary source and destination capacity, transfer costs, and potentially a write pause. Verify interruption and resumption at every phase, including recovery after cutover.

### [07] Give buckets four meaningful properties

**F07 · decision · self-contradiction — open-questions.md:17**

```typescript
bucket('invoices', { lock: '2557d' })
bucket('photos', { public: true })
bucket({ expire: '1d' })
```

- Name establishes shared identity.
- `public` enables anonymous object reads.
- `expire` establishes a lifecycle.
- `lock` establishes immutability for a retention period.

Remove consumer-managed S3 versioning. Version identifiers cannot be preserved uniformly across stores. Generate browser support for the common presigned upload contract rather than making every application repeat CORS settings.

A lock must have real semantics. R2 prevents both overwrites and deletion of protected objects. SeaweedFS trials demonstrated a weaker version-retention behavior. Those are different promises. [R2 bucket locks](https://developers.cloudflare.com/r2/buckets/bucket-locks/).

Require equivalent write-once behavior before admitting a member to that contract.

Cost: retained objects continue consuming storage. Verify conflicting writes, multipart completion, expiration, and preservation of remaining lock periods during movement.

### [08] Restrict B2 to backup for now

**F08 · fault · wrong-fact — open-questions.md:18**

B2 cannot be a transparent application bucket form where applications depend on conditional object writes.

Architecture trial [04] records HTTP 501 from B2, while R2 produced a successful writer and a rejected competing writer in twenty races. B2's documented [Put Object interface](https://www.backblaze.com/apidocs/s3-put-object) does not establish equivalent conditional-write behavior.

Treat B2 as a backup target whose backup protocol does not require that operation. Do not weaken the common application-storage contract.

Cost: potentially another storage vendor; no additional B2 account is necessary merely to use R2.

Unverified: current B2 behavior beyond the archived trial. Repeat trial [04] before changing its eligibility.

### [09] Bound streams by age and bytes

**F09 · fault · coupling — open-questions.md:19**

Explicitly bound both. Derive a byte allocation from the stream's capacity and host resources where none is stated.

Age means the intended maximum retention period. Capacity exhaustion rejects new records visibly rather than silently removing records younger than that period. The plan and telemetry report headroom and estimated time remaining.

An independent calculation at ten 320-byte records per second produces 1.802 GiB in seven days. A 1 GiB store fills in approximately 3.884 days, excluding additional overhead.

This is why an age-only stream contract fails.

Cost: disk allocation rather than unbounded RAM. Verify two streams filling their independent allocations concurrently.

### [10] Adopt OpenFeature and flagd

**F10 · depth · naive-scope — open-questions.md:20**

Configuration settings and feature flags are different concepts.

`setting()` remains deployment configuration. A feature-flag request should expose typed evaluation with targeting, variants, defaults, and change propagation through OpenFeature.

Use flagd as the first self-hosted catalog member. Its documented [in-process provider](https://openfeature.dev/docs/tutorials/open-feature-operator/advanced-topics/) supports local evaluation and synchronization.

A hand-built PostgreSQL table and Valkey subscription would merely start recreating this system.

Cost: the archived estimate is approximately 25 MiB for flagd, not freshly measured. Verify propagation, targeting consistency across SDKs, and disconnected evaluation.

## 03 — Background work

### [11] Replace pgmq and pg_partman with one owned work schema

**F11 · depth · tame-landing — open-questions.md:26, DESIGN.md [122], [300]–[302]**

Use one versioned work schema per participating PostgreSQL database with shared job, lease, receipt, outbox, schedule-slot, and checkpoint tables. Queue identity belongs in rows, not generated SQL object names.

The strongest alternative is not pgmq plus pg_partman. It is **SQL-only pgmq**, which its [v1.13.2 installation documentation](https://raw.githubusercontent.com/pgmq/pgmq/v1.13.2/INSTALLATION.md) explicitly supports, including versioned installation through its Rust client.

Nevertheless, the required delivery-identity, fencing, transactional completion, restore, and checkpoint contracts cross enough of pgmq's existing schema that the owned work schema is the stronger candidate.

The archived throughput comparison does not establish sustainable completed-work superiority. It measured producer ceilings with substantial backlogs.

Cost: no additional server over PostgreSQL. Verify both implementations under equivalent completed-job throughput, retention, upgrade, failure, and recovery cases before removing the extensions.

### [12] Give every queue one receiving home

**F12 · fault · missing-join — open-questions.md:27, DESIGN.md [282], [287]**

A queue that one application owns automatically lives in that application's database. Named cross-app queues need an authoritative receiving relationship.

```typescript
const uploads = queue('uploads');

const media = app('media', python('./media'), {
  needs: { uploads: receive(uploads), db: postgres() },
});
```

Other apps pass `uploads` as senders.

Where the receiver has several databases, `receive` should reference the exact existing database value rather than introduce a separate `queues: true` default affecting unrelated queues.

The sender's transaction commits its outbox. Destination acceptance commits independently with its receipt. The receiving application commits a database effect and valid lease completion together.

The engine owns transfer coordination. An arbitrary application process should not become the infrastructure's only transfer authority.

An independently restored sender or receiver requires reconciliation over a retained recovery horizon.

Cost: application-local storage and bounded transfer connections. A receiver without an application database derives a work database. Verify independent restores and interrupted acceptance.

### [13] Use NATS JetStream for replayable streams

**F13 · depth · naive-scope — open-questions.md:28, BRIEF.md [38]**

I disagree with both proposed implementations.

Choose file-backed JetStream as the default stream member, independently of PostgreSQL queues and Valkey cache/KV stores.

The repository's earlier trial retained 6,553 entries in a 2 MiB stream after 20,000 sends, then demonstrated replay by a new consumer group. Those results are archived, not freshly reproduced.

I independently inspected `async-nats` 0.53.0 locally. Its `stream.rs:1237–1266` exposes `max_bytes`, discard policy, retention, age, and storage type. The supported primitives already exist.

A PostgreSQL log is attractive for sender-local transaction integration, but requires Zirbana to implement log ordering, consumer positions, retention, and stream coordination. That choice becomes restrictive for device fleets and analytics companies.

For a transactional event, PostgreSQL commits the outbox and JetStream receives it durably. Do not claim that the broker's acknowledgment makes an external effect exactly once.

The `time` dependency from `async-nats` warrants a narrowly justified upstream dependency exception.

Cost: archived idle measurement of 3.3 MiB, with meaningful disk and memory consumption under load. Verify ordering, replay, saturation, delivery deduplication, and recovery across the advertised horizon.

### [14] Durable steps enter the first worker design

**F14 · depth · missing-join — open-questions.md:29**

Include:

```typescript
ctx.step(...)
ctx.sleep(...)
ctx.wait(...)
emit(...)
```

Durable execution is essential for media processing, AI runs, payments, provisioning, and onboarding. It should not arrive as a second worker paradigm.

Reuse the queue's ownership, delivery fencing, checkpoint records, retries, and failure handling. Keep checkpoint identity stable across application deployments.

A completed database effect and checkpoint must commit together. External effects instead require durable intent, provider idempotency, and reconciliation.

The strongest alternative is integrating a full durable execution engine such as Temporal. It deserves a complete comparison against the common transaction and footprint constraints, rather than rejection on size alone.

Cost: checkpoint storage and retained work history; no extra dedicated server under the PostgreSQL model.

Verify earlier events, timeout races, interrupted delivery, cancellation, code upgrades, and repeated external effects before calling durable steps complete.

## 04 — Operation

### [15] The engine owns certificate issuance and renewal

**F15 · decision · coupling — open-questions.md:35**

Order a certificate once per identifier set using DNS-01. Persist it independently of individual proxy instances. Synchronize it to every relevant Traefik instance or cluster Secret.

`tend` renews it through one coordinated operation. A replacement machine consumes the same certificate rather than ordering another.

Let's Encrypt permits five certificates for an exact identifier set over seven days. ARI-coordinated renewals have a rate-limit exemption. [Official rate limits](https://letsencrypt.org/docs/rate-limits/).

Independent Traefik issuance fails at replica scale. CI-only renewal couples availability to the code-host scheduler.

Cost: free ACME issuance, existing DNS and state services. Verify concurrent renewers, replaced proxies, and interrupted certificate distribution against ACME staging.

### [16] Use `instant-acme` directly

**F16 · tooling · omitted-caveat — open-questions.md:36**

Use the newest released `instant-acme`, currently 0.8.5. Do not create a helper process to work around a dependency restriction.

The earlier two-row exemption is incomplete for the intended ARI functionality.

I checked the locally installed release:

- `src/account.rs:184–185` gates `renewal_info` behind `time`.
- `src/types.rs:451` exposes the replacement certificate identifier independently.
- `src/types.rs:918–932` gates the renewal-window types behind `time`.

Enable the actual renewal functionality. Admit the dependency paths through `instant-acme`, `rcgen`, and `yasna`, and resolve demonstrated duplicate versions of `base64` and `untrusted` in the workspace.

Retain `jiff` for Zirbana's own time model.

Cost: dependency integration, not another deployed program. Verify with `cargo deny check -D warnings` and a real staging issuance/renewal case.

### [17] Push member images privately now

**F17 · decision · missing-join — open-questions.md:37, DESIGN.md [482]**

Build and publish the immutable multi-platform OCI index privately during development. The catalog pins that exact artifact. The first public release promotes those bytes instead of rebuilding a possibly different image.

GitHub currently provides free [container-registry storage and bandwidth](https://docs.github.com/en/billing/concepts/product-billing/github-packages).

Its [package visibility rules](https://docs.github.com/en/packages/learn-github-packages/configuring-a-packages-access-control-and-visibility) distinguish inherited access from visibility; linking a repository does not automatically make a package public.

Cost: currently no GHCR storage or bandwidth charge; builds still consume compute.

Verify identical index and platform digests after publication and mirror copying. The one-time visibility change remains an explicit release operation.

### [18] One `tend` timer per engine home and supervisor scope

**F18 · fault · coupling — open-questions.md:38, DESIGN.md [251], [488]**

Derive the timer identity from the canonical engine directory and its supervisor scope.

A user may hold multiple independent engine homes. Neither may replace the other's supervision job.

Where a supervisor is unavailable, commands perform overdue sweeps. That is degraded operation, not a guarantee that expired resources disappear without another command.

Cost: negligible timer overhead.

Verify two independent homes, aliases resolving to the same home, removal of a home, absent supervisors, and a restarted machine. The system-scope cleanup issue remains separate from identifying the timer.

### [19] Immutable releases and durable recovery operations

**F19 · decision · missing-join — open-questions.md:39**

A release records:

- Resolved environment and artifact digests.
- Configuration and dependency identities.
- State compatibility and data-transition requirements.
- Execution and promotion outcomes.

Rollback selects a retained manifest for the named environment. It does not revert the repository or automatically reverse arbitrary database changes.

A restore selects a verified backup generation and reconciles state affected by that restoration, including outstanding deliveries and external effects.

Use versioned or lock-protected backup generations, but distinguish immutable backup objects from mutable repository metadata. A bucket-wide lock can prevent legitimate metadata updates.

The engine derives separate recovery capacity from backup size, residency, and availability constraints.

Cost: retained images, backups, transfer, and occasional recovery compute.

Verify interrupted releases, incompatible schema rollback, both source and destination restoration, and recovery after loss of the original deployment.

### [20] Self-host Zitadel from day one

**F20 · decision · wrong-fact — open-questions.md:40**

Self-host on the company's first machine with an owned, stable identity hostname.

The company's directory can then move with its PostgreSQL state as the backend grows.

Zitadel's [published migration procedure](https://zitadel.com/docs/guides/migrate/sources/zitadel) excludes several types of identity state, including passkey authentication and audit history. A hosted migration cannot currently be treated as transparently lossless.

Its [pricing](https://zitadel.com/pricing) lists a free plan but includes custom domains in its $100/month Pro plan.

The archived self-hosted footprint is approximately 420 MiB. That is a meaningful capacity cost, but avoids binding the company's initial user identities to a temporary vendor hostname.

Verify a complete directory relocation with existing accounts, credentials, passkeys, and historical records.

### [21] Use an OpenTelemetry-compatible observation pipeline with Alloy

**F21 · depth · missing-join — open-questions.md:41**

Default topology:

- Grafana Alloy per machine.
- VictoriaMetrics, VictoriaLogs, and VictoriaTraces.
- vmalert and Alertmanager.
- Grafana on demand.
- Engine-owned incident and notification state.

I prefer Alloy over reading Docker's private log files with a general Collector. Its documented [`loki.source.docker`](https://grafana.com/docs/alloy/latest/reference/components/loki/loki.source.docker/) reads through Docker; [`otelcol.receiver.loki`](https://grafana.com/docs/alloy/latest/reference/components/otelcol/otelcol.receiver.loki/) converts to OpenTelemetry logs.

This preserves the existing application protocol and avoids a second collection agent.

Define per-producer budgets, unique instance identity, persistent export buffering, composite alert conditions, and shared failure domains. Do not equate disk free-space thresholds with isolation.

Hosted observation must implement querying, tailing, dashboards, rules, and incident retrieval. Grafana Cloud now defaults new stacks to Grafana-managed alerting rather than pre-provisioned data-source-managed alerting. [Grafana documentation](https://grafana.com/docs/grafana-cloud/observe-and-act/alert-and-measure-reliability/alerting/set-up/configure-alertmanager/).

Cost: the archived 400 MiB estimate applies to the previous topology, not a verified Alloy replacement.

Verify the complete Alloy pipeline against the original Collector, including rotation, downstream outage, cardinality exhaustion, and equivalent alert results.

## 05 — Vendors

### [22] AWS, DigitalOcean, Google Cloud, Azure

**F22 · decision · naive-scope — open-questions.md:47**

All four belong in the product.

My implementation order is:

1. AWS
2. DigitalOcean
3. Google Cloud
4. Azure

AWS has the broadest architectural value for the first provider. It exercises multiple CPU architectures, hosted services, network resources, and a larger range of provisioning relationships. DigitalOcean then proves the same abstractions on a simpler VPS platform.

**Development must not depend on paid AWS usage.** AWS documents a [Free account plan](https://docs.aws.amazon.com/awsaccountbilling/latest/aboutv2/free-tier-plans.html) that does not incur charges, with eligibility and expiration conditions. DigitalOcean currently documents a [$5 signup credit](https://docs.digitalocean.com/platform/billing/signup-credit/) requiring a valid payment method and expiring after 90 days.

Write AWS first regardless of live-account availability. Do not assume credits or eligibility that have not been established.

Verify complete resource lifecycle on each eligible account separately.

### [23] Test providers at three levels

**F23 · tooling · missing-join — open-questions.md:48**

- Use OpenTofu's native test and mock facilities for generated resource relationships.
- Run the actual provider against a compatible local API implementation where one exists.
- Run the common machine baseline on a Lima guest as an owned machine.

The final provider-specific acceptance case must eventually exercise the actual vendor API. OpenTofu explicitly documents that [mock providers](https://opentofu.org/docs/cli/commands/test/) skip real provider resource operations. They cannot establish that the vendor accepted the plan.

Do not publish Lima as another commercial machine vendor merely to satisfy a test harness.

Cost: $0 for offline coverage; the live vendor-specific cases remain subject to actual free eligibility. No paid AWS operation is needed now.

### [24] Hostinger servers are owned machines

**F24 · decision · coupling — open-questions.md:49**

```typescript
machine('box', ssh({ host: address, user: user }))
```

Zirbana should fully manage the backend on an existing Hostinger VPS. It should not promise the same acquisition and destruction lifecycle as EC2 or a Droplet when the vendor does not provide equivalent operations.

The earlier provider review identified prepaid purchasing and missing deletion behavior. Hostinger's current [API reference](https://docs.hostinger.com/api-reference/overview) confirms asynchronous purchase operations. I did not independently reproduce the deletion failure.

A future Hostinger module must establish the lifecycle and billing semantics first.

Cost: the VPS subscription a company already owns. Verify the owned-machine baseline on a disposable host without purchasing another VPS solely for this test.

### [25] Use AWS in concrete examples

**F25 · reduction · structure — open-questions.md:50**

```typescript
machine('web', aws.server({
  size: 't4g.small',
  region: 'us-east-1',
}))
```

Use concrete provider values for realistic examples. Use `ssh(...)` for provider-independent fixtures and examples.

A fictitious `<vendor>.server(...)` placeholder hides whether the actual builder, region, architecture, and size contract work.

Cost: examples incur nothing. Fixtures run offline unless explicitly designated as live provider trials.

Verify regenerated TypeScript, Python, and C# examples after replacing Hetzner references.

### [26] Production mail must deliver

**F26 · fault · self-contradiction — open-questions.md:51**

A bare `mail()` in a production environment means actual delivery, including mail generated by the identity provider.

The engine derives the delivery form when a configured compatible provider exists. Otherwise planning refuses the environment and identifies the missing delivery capability.

Mailpit is automatically derived for local development and previews. A staging environment may deliberately capture mail, but that distinction must belong to the environment's behavior—not an incidental absence of provider configuration.

Resend currently lists 100 messages per day on its [free plan](https://resend.com/pricing). Its [idempotency window](https://resend.com/docs/dashboard/emails/idempotency-keys) is 24 hours. The engine must retain its own delivery records beyond that window.

Cost: $0 within the free allowance; an account and verified domain are still needed.

Verify registration, verification, password recovery, bounce handling, and delayed delivery reconciliation.

## 06 — The ten companies

| Company            | What the recommended form must preserve                                 |
| :----------------- | :---------------------------------------------------------------------- |
| Marketplace        | Independent payment deliveries, composite alerts, payout reconciliation |
| Tenant SaaS        | Workspace-to-cell assignment, durable identity, residency               |
| AI product         | Durable waits, GPU placement, interruption recovery                     |
| Ledger             | Transactional completion, immutable audit data, independent restores    |
| Device fleet       | Disk-backed streams, long replay windows, independent capacity          |
| Media pipeline     | Shared bucket identity, independent worker pools, durable checkpoints   |
| Analytics          | Stream throughput and producer-specific observation budgets             |
| Mobile backend     | Stable identity hostname, notification receipts, regional growth        |
| Shop               | Object lifecycle, inventory transactions, real mail                     |
| Developer platform | Independent deployments, hosted-service parity, outbound delivery       |

Tally can begin on one rented machine with managed object storage and mail, self-hosted identity, PostgreSQL, and the derived observation stack. Adding machines changes placement. Switching to K3s changes scheduling. Changing the PostgreSQL form starts an engine-owned move. Its applications retain the same typed resource identities.

The strongest counterexample remains the **tenant SaaS**. Adding a European cell does not determine which existing tenants belong there. Machine placement cannot derive business ownership. Zirbana needs an explicit tenant assignment relationship whose meaning survives regional growth.

R2 itself distinguishes proximity hints from guaranteed jurisdictions. [Data location documentation](https://developers.cloudflare.com/r2/reference/data-location/). Machine region alone therefore cannot establish complete residency.

## 07 — Independent trials

The following trials ran without creating files or vendor resources.

| Trial                                                               | Result                                                           |
| :------------------------------------------------------------------ | :--------------------------------------------------------------- |
| Seven days at 10 records/s, 320 bytes/record                        | 6,048,000 records; 1.802 GiB                                     |
| Same stream with 1 GiB allocation                                   | Capacity exhausted after 3.884 days                              |
| Receiver restored before acceptance, sender acknowledgment retained | Naive pending count 0; reconciliation recovers 1 delivery        |
| Control plane of two servers                                        | Quorum 2; zero failures tolerated                                |
| Control plane of three servers                                      | Quorum 2; one failure tolerated                                  |
| Timer identity model                                                | Distinct paths produced distinct hashes; identical paths matched |

These are arithmetic and state-model trials, not live infrastructure benchmarks. I also inspected the installed sources of `instant-acme` and `async-nats`, and checked the primary vendor documentation linked above.

## 08 — Amendments and remaining proof

The directing session should replace the decisions as follows.

| Governing decisions                                                 | Replacement                                                                           |
| :------------------------------------------------------------------ | :------------------------------------------------------------------------------------ |
| [75], [110], [156], [170], [180], [527]                             | Forms and environment-owned placement from answers 01–05                              |
| [464]–[468], [531], [548]                                           | Bucket capability and conditional-write contracts from answers 07–08                  |
| [109], [122], [129], [131], [282], [283], [287], [300]–[302], [371] | Transactional work, queue homes, fencing, and recovery from answers 11–12             |
| [264], [313]                                                        | Native disk-backed stream implementation and explicit capacity from answers 09 and 13 |
| [251], [482], [488]                                                 | Image and supervision decisions from answers 17–18                                    |
| BRIEF [37], [38], [53]                                              | Delivering production mail, JetStream, and the owned work schema                      |

The relevant `STANDARD.md` section 08 rows need revised closure conditions:

- **[182]** Queue ownership, fenced completion, delivery reconciliation, and independent restoration pass integrated trials.
- **[192]** Generated bucket capability contracts distinguish supported operations rather than accepting non-equivalent forms.
- **[193]** The roadmap covers integrations, observation, durable execution, and recovery against the ten companies.
- **[194]** Placement, forms, replication, and automatic data movement preserve application contracts.
- **[195]** Independent homes and supervisor scopes pass the timer lifecycle cases.
- **[198]** The chosen observation pipeline passes producer isolation, persistent buffering, metric equivalence, query parity, and incident routing trials.

Contradictory specification locations include `BRIEF.md:69–72,127`, `SHAPE.md:87–164,218–229,518–551`, and `DESIGN.md:1513,1531–1533,1544,1758`.

**What changed:** no repository files, generated files, machine configurations, or vendor resources. The report proposes replacement decisions and identifies their consumers. The filesystem was read-only, so no scratch report could be written.

**Breaks:** none; this is a draft review.

**Unverified:** the complete comparative SQL queue implementation; native JetStream integration with the worker contract; full Alloy observation topology; automatic state and identity relocation; new vendor lifecycles; and the workspace dependency gate. Their proposed trials appear beside the respective answers. Archived research measurements were not presented as freshly executed integration tests, and not every upstream reference in the research inventory was independently reopened. No money was spent.

