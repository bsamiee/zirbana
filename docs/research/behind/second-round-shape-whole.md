BASE: `c45b8f5afb23cc34635f0e49aead6ad7c366714e` · Draft blob: `cb67e327ca919ec287d1ab1997416e2684ca47f3`

# Second round — Whole definition

**Verdict: `overturn`.** Retain the consumer definition's direction, but redesign the release, recovery, and cross-database delivery contracts before accepting phase [R].

The draft improves the declaration considerably. It does not resolve several faults in the six second-round reports. Sections 05.1 and 06 carry forward decisions that those reports overturned, particularly in `delivery.md`, `work-model.md`, and `observation.md`.

The underlying mistake is treating every relationship between resources as something the engine can derive. Placement is normally derivable. Transaction ownership, recovery boundaries, regional assignment, and delivery recipients are not always derivable. A smaller declaration that omits these facts does not make the implementation smaller.

## 01 — Findings ranked by harm

### F1 — `fault` · `wrong-fact` · `shape-whole.md:277,313,647`

**The bucket lock prevents ordinary reconciliation and backup from continuing.**

R2 bucket locks prevent overwrites as well as deletion. Protected objects return HTTP 409. The retained state design requires mutable state and credential records and a lock released by deletion (`phase-07-plan.md:269–276`).

Even if the engine changes state records to immutable revisions, pgBackRest independently maintains mutable repository metadata. Its 2.60.1 `infoBackupSaveFile` writes `backup.info` and its copy at their existing paths.

Sources: [R2 bucket locks](https://developers.cloudflare.com/r2/buckets/bucket-locks/), [pgBackRest 2.60.1 source](https://github.com/pgbackrest/pgbackrest/blob/release/2.60.1/src/info/infoBackup.c#L825-L855).

Replace [new-13]:

> Active state, coordination locks, current-generation references, and native backup repositories retain their required mutation semantics. Immutable state history and independently recoverable backup generations take retention locks. Each generation is published only after its dependencies are present and verified.

Use pgBackRest's native multiple-repository support where applicable instead of copying its live repository indiscriminately.

The first backup target can still be derived. The mistake is assuming every object in it has one lifecycle.

### F2 — `fault` · `missing-join` · `shape-whole.md:363,623`

**Changing the state vendor can lose the engine's knowledge of its existing infrastructure.**

The selected vendor and resource identities are recorded inside the store being replaced. Resolving a new form first can therefore lead the engine to an empty destination rather than the existing state.

`ARCHITECTURE.md` section 04 separates persistent resource identity from live discovery. Discovery alone cannot reconstruct all previous decisions.

Amend [new-1]:

> The backend holds a stable bootstrap identity and locator independent of its replaceable state store. A state-store move identifies both stores, coordinates their mutation authority, verifies the destination, and activates the new locator before retiring the source.

The strongest alternative is retaining an explicit state-store value. It is unnecessarily repetitive during ordinary operation, but stronger than deriving a replacement whose source cannot be located. The persistent locator removes that reason for repetition.

### F3 — `fault` · `self-contradiction` · `shape-whole.md:667`

**The accepted delivery decisions cannot implement environment-specific rollback.**

`delivery.md:476` rolls an environment back by reverting repository commits. A staging failure can thereby revert unrelated production changes. Section 06 inherits this decision despite `behind/second-round-delivery.md` F1–F3.

GitHub Actions' `queue: max` is also limited to 100 waiting executions, and ordering follows admission to the waiting group rather than original dispatch order. It cannot establish the engine's reconciliation order. [GitHub concurrency documentation](https://docs.github.com/en/actions/how-tos/write-workflows/choose-when-workflows-run/control-workflow-concurrency).

Replace delivery [new-6], [new-7], and [new-9]:

> A release has an immutable manifest of resolved artifacts, configuration, dependencies and target environment. Its operation record exists before mutation and advances through recoverable phases. The engine serializes incompatible operations at their resource boundaries. Rollback selects a retained manifest for the named environment. Reverting source code is a separate repository operation.

The engine must account for mixed-version deployments, interrupted migrations, and unknown completion of release tasks.

The current `once: 'release'` describes intent, not exactly-once execution. A process can finish its effect before its completion is recorded.

### F4 — `fault` · `self-contradiction` · `shape-whole.md:398,563,664`

**Independent database restoration invalidates the accepted queue protocol.**

`work-model.md:333` deletes transferred source records and retains origin receipts for one day. Line 351 permits restoring a database independently.

The receiving database can be restored to before accepting work whose source row has already disappeared. Restoring the sender can instead reintroduce work after the destination's receipt expires.

The independent state model produced:

- Receiver restoration: zero pending source messages and zero accepted destination messages.
- Sender restoration: one additional acceptance of previously completed work.
- Replaced lease: two committed handler effects despite fenced message completion.

PostgreSQL's database boundary is real even when both databases occupy one instance. [PostgreSQL 19 database overview](https://www.postgresql.org/docs/19/manage-ag-overview.html).

Replace work-model [new-2], [new-5], and [new-11]:

> Each send has an immutable identity. Acceptance and its receipt commit together at the destination. The source acknowledges confirmed acceptance. Both retain sufficient delivery history for reconciliation throughout the supported recovery horizon. Transactional completion of a stale lease fails the transaction containing the handler's effects. Independent restoration reconciles affected deliveries explicitly.

External effects still require their own reconciliation contract.

### F5 — `fault` · `missing-join` · `shape-whole.md:295,300,639,645`

**A relay event has no independent delivery identity for each subscriber.**

The adopted transfer mechanism removes a source message after moving it. `integrations.md:358` promises forwarding to every subscribing app.

An independent model of two Stripe subscribers produced one verified event, one delivery to `api`, and zero to `accounting`.

Also, runtime worker registration does not establish a sole authoritative receiver across independent databases. The receiving database is currently selected by lexical key order (`work-model.md:335`), which has no relationship to the handler's transaction.

Replace [new-9] and [new-12]:

> Acceptance records the vendor event and one delivery identity per subscribed logical queue atomically. Each destination acknowledges independently. Every named queue resolves one receiving app and transactional database. Where the definition cannot derive those relationships, the consumer states their existing references. Replicas share that destination.

`receive` is not redundant when the declaration cannot derive ownership. The alternative requires a durable, coordinated runtime registration protocol, which adds a dependency to every queue's operation.

### F6 — `fault` · `wrong-fact` · `shape-whole.md:147,281,651`

**Stable logical references are confused with stable connection values and consistent reads.**

The draft promises an engine-held `HOST` under every form. `growth.md:411` instead uses the hosted vendor's hostname.

PostgreSQL verifies the requested hostname against the server certificate in `verify-full` mode. An engine-owned DNS alias is not automatically equivalent. [PostgreSQL 19 TLS documentation](https://www.postgresql.org/docs/19/libpq-ssl.html).

Likewise, `default_transaction_read_only` establishes a session default rather than granting exclusively read-only access. A read-only role also says nothing about replica lag.

Replace [new-15] and amend growth [new-5]:

> A need's identity and property types remain constant. Its concrete connection values follow the resolved form. The engine renews affected processes when those values change. `READ_URL` permits stale reads from its first use and holds read-only privileges; `URL` serves writes and reads requiring primary consistency.

The app's code remains unchanged if the original contract is truthful.

### F7 — `fault` · `naive-scope` · `shape-whole.md:167–174,647`

**The regional design does not establish residency or identify the appropriate recovery capacity.**

R2 location hints are best-effort geographic placement, not jurisdictional guarantees. Cloudflare provides a separate jurisdiction restriction. [R2 data location](https://developers.cloudflare.com/r2/reference/data-location/).

Furthermore, geographical placement of a database says nothing about where its restore runs. The standard GitHub-hosted Linux runner has 14 GB of SSD capacity. A 20 GB database cannot be restored there. [GitHub-hosted runner specifications](https://docs.github.com/en/actions/reference/runners/github-hosted-runners).

Amend [new-13] and growth [new-15]:

> A declared data boundary constrains processing, stores, backups, recovery capacity, queues, observation, and replication. The engine resolves permitted vendor jurisdictions and independently placed recovery capacity from the boundary and actual recovery size. Tenant assignment determines the environment serving the tenant.

Retain derived proximity as the ordinary default. Do not substitute it for residency.

### F8 — `fault` · `self-contradiction` · `shape-whole.md:154,655`

**The retained generated workflow cannot select the promised environment-specific runners.**

`delivery.md:145–179,194–198` produces one job with one runner selection. The command inside it iterates environments. The grown example requires staging on its own runner and production elsewhere.

Replace [new-18]:

> The generated workflow submits environment-scoped execution jobs, selecting each environment's runner. Jobs carry one immutable release identity and observe durable promotion outcomes. Maintenance jobs resolve capacity and placement from the operation's requirements.

One generated workflow file remains sufficient. One execution job does not.

### F9 — `fault` · `missing-join` · `shape-whole.md:635,637,653`

**Identity and mail still infer facts that their declarations do not hold.**

A Node application can contain a browser SPA alongside a confidential backend. Its base alone cannot determine the OIDC client's protocol role. Zitadel distinguishes clients by their ability to retain a client secret. [Zitadel OAuth flows](https://zitadel.com/docs/guides/integrate/login/oidc/oauth-recommended-flows).

The shared mail domain also leaves production and staging claiming the same receiving address. A sending key scoped to that domain cannot determine which environment receives a reply.

Amend [new-7] and [new-8]:

> An identity request names its protocol role where not unambiguous. A single app may hold multiple roles. The mail vendor's account has one event-ingress authority. Outbound delivery records identify their originating environment and recipient; an inbound address has one declared receiving owner or explicit fanout. Non-production delivery captures mail unless another form is selected.

Resend's idempotency window is 24 hours, independently of Zirbana's recovery horizon. [Resend idempotency documentation](https://resend.com/docs/dashboard/emails/idempotency-keys).

Zitadel already provides an HTTP notification provider. Its adapter should enter the same durable mail path rather than retain an SMTP exception. [Zitadel notification providers](https://zitadel.com/docs/guides/manage/customize/notification-providers).

### F10 — `fault` · `wrong-fact` · `shape-whole.md:150,641,668`

**The hosted observation form assumes an alerting API no longer provisioned on new Grafana Cloud stacks.**

Grafana's current documentation says new stacks use Grafana-managed alerting; the previous pre-provisioned data-source-managed alerting is unavailable. [Grafana Cloud documentation](https://grafana.com/docs/grafana-cloud/observe-and-act/alert-and-measure-reliability/alerting/set-up/configure-alertmanager/).

The inherited observation decision also leaves the CLI querying VictoriaLogs after replacing that store.

Replace [new-10]:

> Each observation form implements ingestion, query, tail, dashboard reconciliation, rule evaluation, incident state, notification routing, and retention inspection. One normalized rule expresses a condition independently of the evaluator's provisioning representation. A fresh hosted stack reconciles through its supported interface.

The rule model must support composite conditions. `above` and `below` alone cannot express the marketplace's simultaneous failure-count and failure-rate condition in `coverage.md:19`.

Keep one evaluator and the on-demand viewer. Do not equate one abstract rule with one vendor-specific file format.

### F11 — `structure` · `coupling` · `shape-whole.md:42–45,645`

**The declaration only supports acyclic application dependencies.**

The draft recognizes circular module imports when discussing named queues, but retains eager application-process references.

Consider two applications needing each other's HTTP process. At BASE the JavaScript builder attaches a process reference only after constructing its application (`packages/javascript/zirbana/src/generated/zirbana.ts:565–573`).

I ran both forms on Node v26.13.1:

| Form | Result |
|---|---|
| Applications eagerly importing one another's process | Exit 1, `ReferenceError: Cannot access 'a' before initialization` |
| Both applications referencing independent plain-data identities | Exit 0, both reciprocal references serialized |

Amend SHAPE rule [02]:

> A reference has a stable logical identity independent of the construction of its target. Data declarations bind to that identity. The resolver verifies that each reference has exactly one compatible target.

No delayed closures or language-specific evaluation semantics need enter the document.

## 02 — The strongest alternative

I would reconstruct the product around five values:

```mermaid
flowchart TD
    D["One backend definition"] --> G["Logical resource and relationship graph"]
    G --> P["Resolved placement and member forms"]
    P --> M["Immutable release manifest"]
    M --> J["Durable operation and recovery records"]
    J --> R["Live infrastructure"]
    R --> J
```

The strongest alternative is not returning to a consumer-written collection of Terraform, Kubernetes, migration, CI, and observation files. It is giving the engine the same explicit resource relationships those systems require while retaining its typed declaration.

| Recommended form | Strongest contrary form | Result |
|---|---|---|
| Derived moves | Explicit move declaration | Derivation stands if source identity, transfer method, verification, and cutover are retained independently. |
| Derived first backup target | Stated target | Derivation stands only where the target meets the actual recovery contract. |
| Embedded registry | External durable registry | Embedded distribution stands with independently retained artifacts and recovery proof. |
| One work schema | Versioned SQL-only pgmq | Replacement remains unproved. pgmq v1.13.2 already supports versioned SQL-only installation. |
| Receiver discovered at startup | Resolved receiver relationship | Explicit resolution is stronger unless the runtime ownership protocol is established. |
| Shared instances | Independent instances | Sharing stands as economical placement, not as isolation. |

The original hand-build comparison at line 755 is useful as a surface-area comparison, not proof of equivalent capability. Its quoted line counts, memory, and costs do not establish that either form supplies the complete recovery and delivery guarantees.

## 03 — Tally and the ten companies

Tracing Tally through the revised model:

1. The engine resolves identity, PostgreSQL, Valkey, object storage, mail, and observation.
2. Stripe events acquire independent delivery records for the subscribing queues.
3. The invoice handler commits its database effect and valid completion together.
4. Mail delivery records reconcile independently with the provider.
5. An immutable release manifest follows staging into production.
6. Restoring the invoice database reconciles accepted payments and outstanding work before resuming operation.

The existing draft can express the first step. Its subsequent steps depend on the contracts overturned above.

| Company | What exposes the remaining gap |
|---|---|
| Marketplace | Composite payment alerts and independent event delivery |
| Tenant SaaS | Authoritative workspace assignment, shared identity and residency |
| AI product | Reciprocal service references, queue ownership and correlated durable waits |
| Ledger | Transactional completion and recovery across external financial effects |
| Device fleet | TCP/QUIC ingress, device identity, retained streams |
| Media pipeline | Independent worker capacity, object ownership and interruption recovery |
| Analytics product | Producer-specific resource bounds, replayable retention |
| Mobile backend | Device delivery identity and region-independent notification reconciliation |
| Shop | Shared mail addresses, inventory consistency and independently restored orders |
| Developer platform | Rate limits, API credentials and sufficiently independent deployment cells |

The strongest counterexample is the tenant SaaS, not the machine-less edge company cited in section 05.5. It fits the product's central compute assumption and still breaks its regional model. Moving from Finland to a US cell requires a workspace assignment and routing rule that no machine, environment name, or vendor region can derive.

## 04 — Reductions and contradictions

- `label: 'staging'` repeats the environment's identity in the worked example. Derive the conventional label; retain an override for an independently chosen public name.
- `forms` needs an instance-level resolution rule. Choosing Neon for the billing database alone cannot presently be distinguished from moving every PostgreSQL instance.
- The explicit `backup` target need not return as mandatory. Its independent failure domain and recovery capability are what matter.
- `receive` should not be removed simply to lower the vocabulary count.
- Sections 05.1 and 06 must reconcile the delivery, work-model, queue-model, and observation reports with the same care applied to the growth and integration reports.
- The preview example inherits R2 while retaining delivery decisions written for SeaweedFS. Object ownership, quotas, and cleanup need a resolved per-copy contract.

## 05 — Decisions and remaining work

The following `STANDARD.md` section 08 rows remain open.

| Row | Replacement open text |
|---|---|
| [182] | Resolve each queue's transactional origin and destination, durable acceptance, receiver ownership, keyed-send semantics, fenced completion, and reconciliation across restored databases. |
| [193] | Establish durable release, execution, recovery, integration, and observation contracts across the ten companies; currently missing relationships and categories remain named with corresponding phases. |
| [194] | Establish growth parity for connection contracts, state-store moves, residency, per-instance forms, and recovery capacity without application changes. |
| [198] | Establish equivalent observation read and write planes, normalized alert evaluation, incident delivery, producer budgets, and the supported provisioning interface of each hosted form. |

Affected DESIGN decisions include [42], [59], [61], [62], [109], [129], [131], [161], [178], [180], [282], [287], [301], [371], [450], [528], and [533]. The replacement text belongs with the findings above, rather than entering as a second set of conflicting rules.

Relevant specification contradictions remain at `BRIEF.md:69–72,127`, `SHAPE.md:43–50,215–227,329–336,525–551`, and `DESIGN.md:1250,1360`.

## 06 — Evidence and what stands

The fresh trials used in-memory module evaluation and state models. They establish logical counterexamples, not measured database throughput or live vendor behavior. Current vendor documentation independently confirms the R2 lock conflict, PostgreSQL connection and transaction semantics, pgBackRest metadata mutation, GitHub execution limits, and Grafana Cloud provisioning change.

No repository files, vendor resources, or machine configuration changed. No production-code breaks were applied because this was a draft review.

**What stands:**

- One declaration and one printed document across languages.
- Environment-owned placement and independently derived defaults.
- Tailscale, CoreDNS, and member-native services behind engine-owned relationships.
- Database-per-share, sender-local transactions, and receiver-local transactional completion.
- Thin Stripe events and an engine-owned relay.
- Self-hosted observation from the first machine.
- Immutable release artifacts independent of the live cluster.

**Unverified:**

- Consecutive state-lock acquisitions and backup generations against disposable R2: two complete apply cycles, two `pgbackrest backup` operations, and restoration from each retained generation.
- Interrupted cross-database transfer, independent restoration, stale transactional completion, and concurrent receiver registration: isolated PostgreSQL integration trials against the replacement work schema.
- Hosted observation parity: fresh Grafana Cloud provisioning and identical firing/resolution histories against vmalert.
- Mixed-runner promotion, interrupted state-store movement, and recovery above ordinary runner capacity: generated-workflow execution cases.
- Queue-floor correctness and performance against the strongest SQL-only pgmq alternative: comparative workload with delayed work, concurrent transactions, retries, and late commits.
- Release-specific costs, sustained day-one memory, and every hosted capability in section 04 still require the full integrated live case. This review did not independently reproduce the archived Colima trial.

