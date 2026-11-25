BASE: `59572a0dfd4d872cb9b70f406063a4936b8a82ef`

# Delivery — second-round review

**Verdict: `overturn` — redesign the release and recovery model before landing the drafted decisions.**

The generated workflow, native member backup tools, preview environments, and run-to-completion processes stand as foundations. The proposed release record, rollback mechanism, recovery contract, and execution ordering do not.

I read the committed draft independently of its author's conclusions. References to `delivery.md` below are at `BASE`.

## 01 — Findings ranked by harm

### F1 · fault · self-contradiction

`delivery.md:247–274`, drafted rows [new-6], [new-9]

An environment's rollback reverts the entire repository, including changes belonging to other environments and unrelated apps.

A staging release of revision B can fail after production has successfully released B's predecessor. Reverting staging to an earlier revision changes the desired state of production too. The proposed act cannot honor its own environment argument.

Nor does reverting a tree guarantee an identical rebuild hash: `DESIGN.md:931–936` includes generated Dockerfiles, base pins, and build settings.

**Change:** A release record holds a complete immutable deployment manifest containing resolved artifact digests, configuration references, dependencies, and successful operation receipts. Promotion moves that manifest between environments. Rollback selects a retained manifest for the named environment. A repository-wide source revert remains a separate Git operation. A release whose artifacts cannot be recovered explicitly reports that limitation.

Amend DESIGN decisions [42], [61] and the merge-only reconciliation rule to distinguish deployment selection from desired-state changes.

### F2 · fault · missing-join

`delivery.md:84–87`, `:165–166`, `:322`

The workflow's concurrency group does not establish durable release ordering or mutual exclusion between releases, restores, and backup maintenance.

[GitHub's concurrency documentation](https://docs.github.com/en/actions/how-tos/write-workflows/choose-when-workflows-run/control-workflow-concurrency) admits 100 waiting executions and orders them by when they began waiting, not necessarily their original dispatch order. The draft's assertion that a waiting merge is never cancelled is false.

`ARCHITECTURE.md:135–142` also provides per-unit locks, not a transaction spanning an environment's release.

**Change:** CI submits a revision to the engine's durable reconciliation record. The engine serializes incompatible operations at their affected resource boundaries, persists intermediate progress, rejects superseded reconciliation attempts, and resumes interrupted work. GitHub concurrency remains an execution optimization rather than the authority over release state.

### F3 · fault · coupling

`delivery.md:255–268`

A release can stop with several machines running new processes, others running old processes, and irreversible migration effects already present.

The first-machine watch cannot account for failure on the third machine, failure while applying the deferred removal, or interruption before the release record is written.

**Change:** Write the release record before the first mutation and advance it through explicit phases, recording each completed operation. Monitor every rollout batch. Define rollback as an executable recovery plan over the observed mixed state, not a terminal label applied after the first machine's watch.

The observation model should supply release health signals and objectives. A hard-coded 60-second 5xx comparison is insufficient for workers, ingestion, websockets, and financial correctness.

### F4 · fault · wrong-fact

`delivery.md:364`, `:482`

The pgBackRest retention configuration implements neither the claimed separation of backup and expiration nor seven days of guaranteed recovery history.

The current [command reference](https://pgbackrest.org/command.html) enables automatic expiration after backup by default. Its [configuration reference](https://pgbackrest.org/configuration.html) defaults to retention by backup count, not days.

Seven exactly daily full backups span 144 hours between the oldest and newest.

**Change:**

```ini
expire-auto=n
repo1-retention-full-type=time
repo1-retention-full=7
```

Derive archive retention from that policy and measure the actual recoverable interval. Separate expiration from backup creation and verify both against the actual repository vendor.

### F5 · fault · omitted-caveat

`delivery.md:356–391`

The recovery model equates successful restoration of one PostgreSQL backup with recoverability of the whole backend.

PostgreSQL archives completed WAL segments, not individual committed transactions. The [PostgreSQL 19 WAL configuration reference](https://www.postgresql.org/docs/current/runtime-config-wal.html) describes the resulting delay and the role of `archive_timeout`.

Valkey snapshots, object storage copies, PostgreSQL WAL, and external payment events do not share a recovery point. For the ledger company, restoring SQL independently can leave payment-provider state irreconcilable.

**Change:** Every recoverable member reports its verified recovery interval, recovery granularity, archive lag, backup lineage, and restore duration. A backend restoration reports which members share a consistent recovery point and which require reconciliation. Do not advertise backend-wide point-in-time recovery where only individual members provide it.

### F6 · fault · missing-join

`delivery.md:364–379`

A scheduled copy of a live backup repository is not necessarily a recoverable secondary repository, and the draft never verifies the secondary.

Backblaze's [application key capability documentation](https://www.backblaze.com/docs/cloud-storage-application-key-capabilities) distinguishes permanent version deletion from other object operations. A restricted writer alone is not proof of an independently recoverable backup.

**Change:** Publish a secondary recovery generation only after the member's complete required backup objects and archive dependencies are copied and independently verified. Expiration must account for both repositories' recovery generations.

Use immutable backup generations or the vendor's native retention capabilities rather than treating ordinary object synchronization as a recovery guarantee.

### F7 · fault · self-contradiction

`delivery.md:28`, `:361`, `:487`

The worked company's state store rests on a conditional-write capability that the phase 7 plan explicitly leaves unsettled.

`phase-07-plan.md:228` records the unresolved B2 lock trial. Furthermore, the proposed recovery of stored state from vendor object versions does not hold when the state store uses R2.

R2 documents [atomic conditional writes](https://developers.cloudflare.com/r2/api/s3/conditional-operations/) but does not implement `PutBucketVersioning` in its [S3 compatibility table](https://developers.cloudflare.com/r2/api/s3/api/).

**Change:** Draw R2 as the state store pending the B2 trial. Keep versioned, immutable state history through the store's own record mechanism rather than assuming vendor object versioning.

This is also a prerequisite to F2, not a delivery-phase detail.

### F8 · fault · self-contradiction

`delivery.md:194–199`, `:169–179`, `:461–466`

The generated workflow does not implement its own event-effect matrix.

A `merge_group` is a check of a candidate revision, not a default-branch deployment. The current expression classifies it alongside non-PR operations. Conversely, preview creation and removal are mutations, but the draft assigns PR operations only a planning credential.

[GitHub documents merge-group events](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows) as checks of a distinct merge-group revision.

**Change:** Generate separate execution boundaries for candidate checks, preview reconciliation, default-branch releases, and maintenance. Derive their capabilities and runner selection from those effects. Keep the engine implementation shared.

Split the bootstrap and execution contracts accordingly; do not equate an event's name with its authority.

### F9 · fault · self-contradiction

`delivery.md:255`, `:322–325`, `:345–348`

`once: 'release'` promises execution semantics that neither a subprocess nor a Kubernetes Job provides.

A task can complete its external effect before the engine records success. Retrying after interruption repeats that effect. The proposed backfill deduplication also contradicts `DESIGN.md:434`, which explicitly frees the message key after completion.

**Change:** A release task is retryable work with a persistent execution identity and receipt. Its contract distinguishes success, failure, and unknown completion. Backfills use a durable operation identity and transactional completion rather than a transient queue key. A task that cannot safely repeat must require resolution of an unknown outcome.

Under a cluster, place it through the scheduler, not the environment's `on`, which `SHAPE.md:332` refuses.

### F10 · fault · naive-scope

`delivery.md:60–77`, `:280–307`

The grown example fails the existing placement rules before reaching delivery.

`api.processes.web` retains the default of one replica but is assigned two machines. Decision [527] refuses fewer replicas than placements. `SHAPE.md:330` separately refuses a routed process spanning two machines.

Preview isolation also remains incomplete: a quota on a bucket does not isolate its shared server's failure, throughput, or metadata capacity. The draft admits that quota enforcement remains untried.

**Change:** Adopt the placement and balancing form settled by the growth round before demonstrating the grown backend. Treat a preview as an instantiated environment with independent state, capacity admission, lifecycle, and integration settings.

The model must derive preview-specific callback addresses, webhook destinations, and non-production external integration forms, not merely database names and secrets.

### F11 · fault · missing-join

`delivery.md:370–375`

The restore surface describes PostgreSQL operations but promises restoration for every stateful member and hosted form.

`restore api.db` is ambiguous when staging, production, and multiple preview copies all contain that share. Restoring a database through `pg_dump` also requires preserving database-level settings, privileges, roles, extensions, and applicable tablespace requirements.

The [PostgreSQL 19 pg_dump reference](https://www.postgresql.org/docs/current/app-pgdump.html) distinguishes database contents from cluster-global objects.

**Change:** Every restore identifies the environment, resolved instance or share, and recovery generation. Each member implements the same restore contract through its own driver. Stage restoration separately, validate it against the current declaration, and persist the cutover outcome.

An unsupported restoration is a form gap under decision [70].

### F12 · fault · wrong-fact

`delivery.md:406`, `:488`

The stated OpenTofu command cannot supply the exit status claimed in its accompanying table.

[OpenTofu's plan reference](https://opentofu.org/docs/cli/commands/plan/) assigns exit status 2 to a nonempty diff only with `-detailed-exitcode`.

**Change:**

```sh
tofu plan -refresh-only -json -detailed-exitcode
```

Keep that observation distinct from desired-state drift: refreshing tracked attributes alone does not establish whether the current definition would change them.

### F13 · fault · cost

`delivery.md:222–223`, `:414–424`

The CI estimate uses arm64 pricing for the 3,000 PR minutes that the workflow actually allocates to `ubuntu-latest`, an x64 runner.

GitHub's [runner pricing](https://docs.github.com/en/billing/reference/actions-runner-pricing) and [included usage](https://docs.github.com/en/billing/reference/product-usage-included) confirm the applicable rates and allowance.

| Workload | Monthly cost |
|---|---:|
| 3,000 x64 PR minutes | $18 |
| 1,200 arm64 apply minutes | $6 |
| Total beyond $12 allowance | $12 |
| Excess with self-hosted applies | $6 |

The draft states $9 and $3, respectively.

**Change:** Separate committed capacity cost from modeled variable usage, allocate account-wide allowances once, and expose assumptions for request volume, storage growth, transfer, backup traffic, and runner usage.

### F14 · decision · self-contradiction

`delivery.md:19–31`, `:58–65`, `:356–367`

The delivery draft and its peer draft prescribe incompatible forms.

`shape-whole.md:113` derives the repository, state store, backup, secrets, and private network. Its line 147 prescribes weekly fulls, daily differentials, fourteen-day retention, and Valkey AOF copies. Delivery prescribes explicit backup targets, daily fulls, seven-day retention, and RDB copies.

**Replacement decision:**

> Delivery consumes the resolved account, environment, member, and placement model. It introduces no consumer declaration for a value the engine already derives. Backup policy and recovery capability are defined once, at the member and environment boundaries, and shared by delivery, growth, observation, and planning.

## 02 — Strongest alternative

A conventional implementation using generated CI, an immutable image registry, Kubernetes Jobs or native one-off containers, pgBackRest, and persistent deployment manifests establishes the important division without requiring another consumer-authored infrastructure file.

GitHub's workflow remains the trigger. It no longer acts as the durable deployment coordinator.

```mermaid
flowchart TD
    A[Repository revision] --> B[Candidate checks]
    B --> C[Immutable release manifest]
    C --> D[Staging release]
    D --> E[Production promotion]
    E --> F[Deployment record]
    F --> G[Recovery and rollback]
    H[Member recovery records] --> G
    I[Observation signals] --> D
    I --> E
```

The strongest counterexample to using Git history as deployment history is an independently failed regional deployment. The manifest approach preserves the healthy region without reverting the whole repository.

## 03 — The ten companies

| Company | Remaining failure of the draft |
|---|---|
| Marketplace | No objective-based rollout or correct multi-machine rollback |
| Tenant SaaS | Regions incorrectly participate in one linear release sequence |
| AI product | Repeated backfills and unmodeled inference costs |
| Ledger | Recovery lacks cross-system reconciliation |
| Device fleet | Device release and rollback remain unserved |
| Media pipeline | Object recovery and secondary-copy consistency are unproven |
| Analytics product | Analytical member restoration remains unserved |
| Mobile backend | Per-user database recovery remains unserved |
| Shop | Preview integrations and framework migration recovery are unspecified |
| Developer platform | API-version compatibility and objective-based rollout are unserved |

## 04 — Trials and evidence

Freshly checked through read-only calculations and committed specifications:

- Default replica count 1 against placement count 2: refused under decision [527].
- Seven daily backup generations: 144-hour span between oldest and newest.
- One running workflow and 100 waiting: the next execution exceeds GitHub's documented queue limit.
- CI cost model: $24 gross, $12 excess on the draft's mixed architectures.

I could not retrieve the previous reader's scratchpad trial logs or vendor fact files; the supplied path was absent. No container, cloud resource, repository, or credential was created. I did not repeat the draft's PostgreSQL, Valkey, or SeaweedFS measurements, and they remain author-reported rather than independently verified.

## 05 — Decisions and open rows

Amend DESIGN [42], [59], [61], [62], [77], [178], [188], [328], [358] and [527] where indicated above. Do not land [new-6], [new-7], [new-9], [new-12], [new-13], or [new-14] in their present form.

**STANDARD §08 [193] replacement status:**

> Delivery's inventory and native tools are identified. Release identity, environment promotion, interrupted-release recovery, backup generations, and member restoration await a coherent design and live trials. Phase [08] depends on these decisions and the resolved growth and observation forms.

**What stands:** One generated code-host workflow; shared engine logic; member-native backup tools; declarative previews; framework-owned migrations; scheduled drift reporting. None requires a second consumer-authored configuration paradigm.

**Unverified:**

- B2 conditional store locking and restricted-key backup operation: phase 7 trial [04] and a complete pgBackRest backup/expiration cycle.
- Secondary recovery: copy a complete recovery generation, disconnect the primary repository, and restore solely from the secondary.
- Hosted CI: one execution of every event against a disposable repository, including runner selection and `Control.Solve` cache export.
- Preview isolation: concurrent bounded workloads on SeaweedFS 4.55.
- All remaining version-specific framework and provider claims in section 04; the missing research files prevent full verification.

No repository files changed. No mutation breaks apply to this draft review.