BASE: `0d2c7867d5c8a0d972a966be109c66f4fb76390a`

# Second round — Observation

**Verdict: `overturn`.** Keep OpenTelemetry as the application boundary and the Victoria stores as the leading small-machine candidates. Redesign the placement, collection, metric identity, rule evaluation, and notification contracts before landing the sixteen drafted decisions. The measurements establish resource consumption under particular workloads, not the operational guarantees the decisions claim.

## 1. Findings, ranked by harm

### F1 — fault · coupling · `observation.md:475–484`

The sharing analysis mistakes a process-wide memory limit for isolation between producers.

At Collector v0.166.0, `processor/memorylimiterprocessor/README.md:27–55` explicitly describes refusing incoming telemetry when the Collector exceeds its soft limit. A busy application can therefore interrupt observation of an unrelated application sharing the Collector.

The proposed `cardinality_guardian` does not establish a bound. Its tagged README at lines 51, 57, 124 and 205–216 establishes that:

- It detects cardinality growth, not absolute cardinality.
- Stable, high-cardinality series remain.
- Cumulative sums and histograms fall back to tagging instead of reaggregation.
- Tagging alone does not prevent ingestion.

There is also a wrong precedent: decision [264] concerns **streams under `noeviction`**. The cache's eviction contract is decision [263].

**Replacement:** Observation explicitly distinguishes its shared availability and retention contract from each producer's ingestion budget. A producer exceeding its budget must not prevent collection of another producer's ordinary workload. Derive bounded rates, queues and cardinality from placements and available capacity; test two producers simultaneously before asserting isolation.

### F2 — fault · missing-join · `observation.md:97–117,385,538,546`

The proposed topology does not connect Collectors on different Docker hosts to the telemetry network on `watch`, while its cluster form assumes Docker networking exists under K3s.

`SHAPE.md:331–336` requires cross-machine networking, prohibits an environment's `on` under cluster scheduling, and requires a stated move for stateful instances. These conditions are missing from the observation topology.

I read the cluster documentation at the actual releases:

| Store | Cluster support | Important distinction |
|---|---|---|
| VictoriaMetrics v1.157.0 | `vminsert`, `vmselect`, `vmstorage` | Storage replication supported |
| VictoriaLogs v1.54.0 | `vlinsert`, `vlselect`, `vlstorage` | Sharding, not native storage replication |
| VictoriaTraces v0.13.0 | `vtinsert`, `vtselect`, `vtstorage` | Trace-ID sharding; external replication |

VictoriaLogs and VictoriaTraces explicitly support incorporating existing single-node storage into their cluster architecture. Their tagged `docs/*/cluster.md` files settle the documentary portion of the draft's cluster question.

**Replacement:** Scheduling determines how components run, not whether a store must become distributed. Retain single-node stores under K3s where appropriate. Resolve machine-to-machine endpoints through the existing network placement model. A distributed store must state its replication, query completeness and migration behavior independently.

### F3 — fault · wrong-fact · `observation.md:379,476,564`

The stores do not possess the independent disk bounds the draft attributes to them.

`VictoriaLogs@v1.54.0:app/vlstorage/main.go:37–39` and `VictoriaTraces@v0.13.0:app/vtstorage/main.go:39–41` make their percentage limits properties of the containing filesystem. They drop older daily partitions; they do not reserve disk capacity for PostgreSQL.

`VictoriaMetrics@v1.157.0:app/vmstorage/main.go:78` stops accepting data when the minimum free-space threshold is reached. That is not an independently enforced storage allocation.

**Replacement:** Distinguish retention targets, filesystem capacity reservations and ingestion refusal. Observation must account for all its stores, container logs and exporter queues when allocating disk. Refuse configurations whose combined allocations cannot fit. Do not mark filesystem sharing as bounded merely because a store eventually stops accepting writes.

### F4 — fault · wrong-fact · `observation.md:234–240,542`

The draft replaces Docker's supported log-reading interface with direct dependence on Docker's private files.

Docker explicitly advises against external access to `json-file` storage. Its documentation recommends the existing `local` driver for ordinary Docker installations. [Docker logging documentation](https://docs.docker.com/engine/logging/drivers/json-file/)

The strongest alternative was dismissed prematurely. At Alloy v1.22.0:

- `loki.source.docker` reads through Docker and maintains positions.
- `otelcol.receiver.loki` converts those records to OTLP.
- `otelcol.exporter.otlphttp` takes individual signal endpoints.
- `otelcol.connector.exceptions` wraps the upstream exceptions connector.
- Embedded exporters cover PostgreSQL, Redis, cAdvisor and black-box probes.

These members exist in the tagged Alloy repository. They remove the private-file dependency without requiring Loki as the store or a second collector.

Alloy's different metric names and lack of the Collector's `sql_query` receiver remain real costs. They need a comparative implementation of queue metrics, not a dismissal based on configuration syntax or release lag.

**Replacement:** Compare the complete Alloy and OCB pipelines using the same Victoria stores, including PostgreSQL queues, Docker log rotation, restart recovery and normalized metrics. Retain Docker's `local` driver unless the result establishes a better supported path.

### F5 — fault · omitted-caveat · `observation.md:103,291,542`

The successful log outage trial measures recovery when the Collector stops, not recovery when a downstream store refuses data.

At contrib v0.166.0, `receiver/filelogreceiver/README.md:68,310–314` establishes that receiver retries are disabled by default, and persisted read offsets do not guarantee downstream delivery.

The draft names no persistent exporter queue, queue capacity, retry duration or behavior when rotation removes unread records. OpenTelemetry documents these as separate data-loss cases. [Collector resiliency](https://opentelemetry.io/docs/collector/resiliency/)

**Replacement:** Define one bounded delivery contract covering receiver offsets, downstream outages, queue persistence and exhaustion. Test store outage, Collector termination during that outage, container rotation and recovery together. Expose any lost interval rather than presenting surviving records as complete history.

### F6 — fault · missing-join · `observation.md:102,376–377,540,558`

The proposed resource attributes cannot uniquely identify replicas, and metric-name normalization alone does not make PromQL portable.

OpenTelemetry requires `service.instance.id` to distinguish concurrent instances of the same service. The drafted variables do not include it. [Service semantic conventions](https://opentelemetry.io/docs/specs/semconv/registry/entities/service/)

Mimir's tagged `mimir-3.2.6:pkg/util/validation/limits.go:391–398` separately controls suffixes, resource-attribute promotion, translation strategy and delta ingestion. Grafana Cloud also places unpromoted resource attributes in `target_info`; the custom `zirbana.process` attribute is not among its default promoted attributes. [Grafana Cloud OTLP mapping](https://grafana.com/docs/grafana-cloud/send-data/otlp/otlp-format-considerations/)

**Replacement:** Define a normalized observation schema holding backend, environment, machine, application, process and unique runtime instance identity. Derive each signal's representation from it. Metric portability tests must cover two replicas, counters, histograms, units, temporality, attribute promotion and identical rule results across the supported stores.

### F7 — fault · wrong-fact · `observation.md:401,435–436,556`

Error tracking is materially less capable than the draft claims.

At contrib v0.166.0:

- `connector/exceptionsconnector/factory.go:32–34` adds both exception type and **message** as default metric dimensions.
- `connector_metrics.go:150–188` produces cumulative counters without copying the originating resource into the metric resource.
- Lines 195–204 retain a map of exception keys without an eviction policy.
- `connector_logs.go:137–170` places stack traces in logs, not metric values.

An alert over a metric cannot recover a stack trace merely because the logs store contains one. Two independent `TimeoutError` faults cannot be distinguished by exception type alone. Identical counters from separate Collectors additionally require distinct writer identity.

**Replacement:** Classify exceptions by bounded fault identity, preserve the corresponding log and trace references, and separately retain incident state. Derive count and occurrence windows from counters; obtain a representative stack from its correlated record. Test recurrence, independent faults with one exception class, restarts and multiple Collectors.

### F8 — fault · naive-scope · `observation.md:61–69,395–406,558`

`above` and `below` cannot express the first worked counterexample in the coverage inventory.

The Marketplace requires failures greater than five **and** failure rate greater than twenty percent over thirty minutes (`coverage.md:19`). A comparison against a cumulative counter is not a comparison against failures during a window. A histogram, rate, gauge and ratio need different interpretations.

**Replacement:** Make an alert a typed condition over a measurement, aggregation, time window and grouping, with composable conditions and explicit missing-data behavior. Render it into the member's query model. Derived rules use the same condition types as consumer rules.

The ledger example becomes a condition over the current unsettled-balance gauge, not a universal interpretation of an instrument name.

### F9 — fault · self-contradiction · `observation.md:130,416–430,552,566`

The draft gives one rule two evaluators and makes the code-delivery system an obligatory notification transport.

At VictoriaMetrics v1.157.0, `docs/victoriametrics/vmalert.md:435–449` requires both remote-write and remote-read configuration for alert-state restoration. The draft includes neither. Alertmanager provides routing; the evaluator does not need Grafana to remain running.

GitHub's workflow dispatch API confirms another distinction: returning a run ID is conditional on requesting run details, and dispatch acceptance is not completion of the issue update. [Workflow REST API](https://docs.github.com/en/rest/actions/workflows#create-a-workflow-dispatch-event)

**Replacement:** Select one evaluator for equivalent metric rules; keep Grafana as the viewer. Route normalized firing and resolved events independently of deployments. Treat repository issues as one destination, not as the incident-state implementation.

The strongest alternative is vmalert plus Alertmanager, with an engine-owned issue destination using the code host's issue API. Test state restoration, duplicate notifications, out-of-order resolution, destination downtime and recovery. Do not claim that alternative is proven until the live routing case passes.

### F10 — fault · cost · `observation.md:425–432,509–518`

The zero-cost outside-probe claim does not scale even within the vendor limits the draft lists.

Cloudflare Free permits fifty subrequests per invocation and six simultaneous outgoing connections. A developer platform with fifty-one independently probed routes exceeds the former before reporting any failure. [Workers limits](https://developers.cloudflare.com/workers/platform/limits/)

A GitHub scheduled probe running every thirty minutes consumes 1,440 minimum-duration jobs per thirty days. With one notification every five minutes, total jobs reach 10,080 and cost $20.16 even on the $0.002/minute Linux slim runner, against the $12 included allowance. Deployment jobs share that allowance. [Runner pricing](https://docs.github.com/en/billing/reference/actions-runner-pricing) · [Included usage](https://docs.github.com/en/billing/reference/product-usage-included)

**Replacement:** Allocate probes against account-wide limits, including failure reports, retries and dispatch costs. Keep independent probe state and distinguish target failure from probe failure. Report estimated usage in the plan, and derive batching or placement rather than requiring the consumer to write another monitor file.

### F11 — fault · missing-join · `observation.md:74,322,449–450,563`

Changing exporters does not preserve observation's read plane.

The hosted example removes VictoriaLogs, but `logs` still queries VictoriaLogs. Grafana Cloud uses LogQL, and its alert provisioning API is not compatible with the self-hosted file format. [Grafana Cloud provisioning](https://grafana.com/docs/grafana-cloud/observe-and-act/alert-and-measure-reliability/alerting/set-up/provision-alerting-resources/http-apis-provisioning/)

**Replacement:** An observation form implements collection, query, tail, dashboard reconciliation, rule evaluation, incident retrieval and retention inspection. Validate these capabilities before selecting it. The CLI and MCP use one observation interface, not provider query languages for their ordinary operations.

### F12 — fault · coupling · `observation.md:114,560`

The engine cannot report every act through a forward that act already holds because some acts have no such forward.

At BASE, `crates/cli/src/commands/plan.rs:43–49` creates a named environment's plan from placement alone. The first `apply` creates the Collector that would receive the event announcing that application.

**Replacement:** Capture operation outcome locally before attempting export. Deliver observation independently of command success or the existence of its destination. A failed first installation must remain diagnosable, and `plan` must not provision infrastructure to report itself.

## 2. Coverage and consumer shape

The two-store-placement examples do not establish decisions [69] and [70].

| Company | Remaining observation gap |
|---|---|
| Marketplace | Composite and grouped window conditions |
| Tenant SaaS | Regional isolation, per-tenant and hosted database observation |
| AI product | Model usage and cost, token measurements |
| Ledger | Durable incident state, queue age and lock observations |
| Device fleet | Absolute cardinality bounds and broker observation |
| Media pipeline | Worker-pool capacity, interruption and rendition-cost measurements |
| Analytics product | Ingestion lag and analytical-store observation |
| Mobile backend | Push delivery outcomes and account-level limits |
| Shop | Equivalent identities and queries across regions |
| Developer platform | SLO-based release evaluation, external status and probe limits |

For the shop, moving its stores to `watch` must work without changing application code, but requires an actual network join and a state move. The currently documented move has no consumer shape.

The device fleet defeats the stronger assumption that one general-purpose Collector and one environment-wide storage budget establish adequate observation for all workloads. Observation of the broker and ingest infrastructure must survive legitimate high-cardinality device measurements.

Two consumer naming reductions also remain:

- `alerts` describes both conditions on apps and destinations on environments. Conditions and notification destinations are different concepts.
- The sole telemetry instance is derived, yet moving it introduces the otherwise meaningless name `main`. Retuning the derived instance should not require a second identity.

## 3. Trials and evidence

Fresh checks in this round:

- GitHub release lists confirm Collector and contrib v0.166.0, Alloy v1.22.0, VictoriaMetrics v1.157.0, VictoriaLogs v1.54.0, VictoriaTraces v0.13.0, Grafana v13.3.2, Mimir 3.2.6 and Alertmanager v0.35.1. Collector **core** was published on November 23 at 22:26 UTC; contrib followed November 24.
- Read tagged source for the cardinality processor, error connector, file receiver, memory limiter, Alloy bridge and the three stores' clustering.
- Executed deterministic counterexamples: fifty-one probes exceed fifty subrequests; two exception sites collapse into one type-based group; two replicas collapse into one identity without an instance identifier; the notification workload costs $20.16 on the cheapest cited runner.
- `crane digest ghcr.io/open-telemetry/opentelemetry-collector-releases/opentelemetry-collector-contrib:0.166.0` exited 1 with credential-helper error `(-50)`. It did not establish whether the index exists.

The earlier resource measurements remain archived evidence. I did not rerun them or create live resources; the session was read-only.

## 4. What stands

- Observation belongs in every environment by default.
- Standard `OTEL_*` variables correctly configure OpenTelemetry rather than introducing another prefix.
- The three Victoria stores are promising small-machine defaults, independently of ClickHouse as an analytical member.
- Grafana starting on demand under `local` has a substantial measured resource benefit.
- Engine-generated dashboards, rule definitions and collection configuration fit decision [71].
- The OCB distribution is smaller than contrib in the reported trials, although it has not defeated the strongest alternative that avoids Docker's private log files.

## 5. Decision and open-row amendments

**Replace the disposition of STANDARD [198] with:**

> Observation's small-machine and local footprints have archived measurements, and the current VictoriaMetrics, VictoriaLogs and VictoriaTraces releases support cluster forms. Before the design lands, establish the producer isolation and delivery contract, cross-machine placement, normalized signal identity, portable rule conditions and one evaluator, durable incident routing, and the complete hosted read plane. Compare OCB against Alloy's Docker API-to-OTLP pipeline. The observation phase shall not assert equivalence between local, machine, cluster and vendor forms until those behaviors have live cases.

Amend drafted decisions [new-1] through [new-16] using F1–F12. Retain BRIEF [69]–[72] without narrowing their scope.

**Unverified:**

- Full Alloy versus OCB comparison, including queue SQL metrics.
- Collector index publication, using `crane digest` with a functioning public registry credential helper.
- Live cluster migration and loss of a storage node.
- Unified alert evaluation and incident routing with restart recovery.
- Python dependency integration, interactive `exec`, PgBouncer exporter, OBI with rustls, and the external probe trials already named in section 09.

**Breaks:** Not applicable to a read-only draft audit. No repository files, generated files, images or machines were changed.

The complete report is delivered here because the filesystem sandbox did not permit writing the requested scratch report.

