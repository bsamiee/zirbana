# [OBSERVABILITY]

Metrics, logs, traces, exceptions and operational history share a project, environment, app, resource and release identity. The definition supplies collection, retention, objectives and destinations.

Today the [telemetry package](../../crates/observability/telemetry/README.md) exchanges OTLP, scrapes Prometheus and keeps a SQLite store with a separate age for each signal. It reads metrics back as series and sends a collector what it has yet to accept. The [monitoring package](../../crates/observability/monitoring/README.md) probes HTTP, TCP and TLS endpoints, keeps their checks apart from telemetry, evaluates availability and burn rates, and alerts on thresholds over metric series or other samples. Deployment samples machines and services, imports release events, reads supported charges, accepts explicit export destinations and sends availability alerts to one webhook. It has no command for threshold alerts. The unattended deployment, service catalog and remaining alert contracts below are the target.

## [01]-[COLLECTION]

| [INDEX] | [SOURCE]         | [OBSERVATION]                                                            |
| :-----: | :--------------- | :----------------------------------------------------------------------- |
|  [01]   | App              | OTLP metrics, logs and spans annotated with its release                  |
|  [02]   | Host and runtime | CPU, memory, I/O, pressure, restarts and output offsets                  |
|  [03]   | Data service     | Capacity, wait time, replication lag, retention and recoverable position |
|  [04]   | Queue, stream    | Depth, oldest work, attempts, dead letters and consumer lag              |
|  [05]   | Route and edge   | Request counts, errors, latency, certificate age and reachability        |
|  [06]   | Deployment       | Operation receipts, releases, moves, backup and rotation history         |

Use an OpenTelemetry Collector on selected machines or as a cluster workload. Collect from host facilities, runtime output, native service APIs and Prometheus exporters. Retain the source cursor where a log transport supports one. Samples preserve timestamp, units, instrument kind, counter reset and known observation interval. A read failure or absent sample stays unknown. Retain independent samples when one target fails.

Apps receive standard OTLP environment variables and resource attributes. Entries in `env` can replace them. In a named environment, an app's own signals and the metrics of its container share these attributes:

| [INDEX] | [ATTRIBUTE]                   | [VALUE]                                                      |
| :-----: | :---------------------------- | :----------------------------------------------------------- |
|  [01]   | `service.namespace`           | Backend                                                      |
|  [02]   | `deployment.environment.name` | Environment                                                  |
|  [03]   | `service.name`                | App                                                          |
|  [04]   | `service.instance.id`         | Container name, which stays the same from release to release |
|  [05]   | `host.name`                   | Machine as declared                                          |
|  [06]   | `zirbana.application`         | Process of the app                                           |

Signals of the app also state its release as `service.version` and `deployment.id`. Metrics add the container's ID as `container.id`.

Instrumentation follows the app's language and dependency graph. An explicit eBPF selection reports its available kernels, signals and access requirements. Scope labels to bounded dimensions, with request and other high-cardinality identities available for trace and log correlation. [OpenTelemetry resource conventions](https://opentelemetry.io/docs/specs/semconv/resource/)

## [02]-[STORAGE_AND_QUERY]

Local sessions use bounded local storage. Named environments select storage and retention per signal and an independent alerting path. Self-hosted choices include the VictoriaMetrics family, Grafana Mimir, Loki and Tempo, and ClickStack. Hosted choices include Grafana Cloud, Datadog, Honeycomb and CloudWatch. Generic OTLP receivers accept exports. History and alert evaluation require query and rules interfaces.

Size ingestion rate, sending queues, disk, label cardinality and retention independently. A persistent sending queue survives the collector process within its configured storage and retry limits. Report queue saturation, refusal and record loss separately. An accepted export and a stored queryable record are different observations. Keep pipeline health available through a path that survives loss of the monitored backend. [Collector internal telemetry](https://opentelemetry.io/docs/collector/internal-telemetry/)

Queries use consistent resource and time selectors across current and retained stores. A supplier move can export to both destinations and preserve history in the prior store until its retention ends. Boundaries and duplicate signals remain visible in joined results. Dashboards derive from current resources and release annotations. Exception grouping uses service, error type and application frames, with a mapping compatible with the emitted release where available.

## [03]-[OBJECTIVES_AND_ALERTS]

Objectives state target, measurement window, population and valid events or intervals. Default public route availability is 99.9% over 30 days. Latency objectives define eligible requests and a duration threshold. Missing observations, empty windows and measured failures have different outcomes. Release analysis applies matching population rules to candidate and predecessor and requires sufficient evidence for a decision.

Evaluate error-budget burn using paired windows. Multiply budget fraction by objective period and divide by the long window. In a 30-day window, page at 2% in 1 hour or 5% in 6 hours, and ticket at 10% in 72 hours, with shorter corroborating windows. Derive rates for other periods from the configured policy. [Google SRE workbook](https://sre.google/workbook/alerting-on-slos/)

- Derive alerts for unreachable routes, missed work, database saturation, dead letters, replication lag, disks and backup age
- Support environment overrides and rules for count, ratio, percentile, current value and absence
- Identify an alert by its rule name and subject. Changed settings continue it, and each receiver told that it fires learns when it ends
- Correlate alerts by subject and condition. Record state changes, notification attempts and receipts
- Mute dependent notifications under declared correlation while keeping their evidence
- Route notifications to Alertmanager, PagerDuty, incident.io, Slack, Microsoft Teams, email or webhooks. Expose unresolved deliveries
- Show alerts in inspection only when no destination is configured
- Use an independent heartbeat to detect evaluator outages

## [04]-[REACHABILITY]

Probes run from selected caller networks and independent sites. An HTTP probe includes DNS, connection, TLS and route response. A TCP probe observes a connection, and a TLS probe additionally checks the handshake. A private route needs an eligible private probe. A public status page shows the selected public observations and their freshness without publishing internal names or failure details.

Use self-hosted Gatus or a probe on independent capacity, AWS Route 53 health checks, Google Cloud uptime checks, Azure availability testing, Better Stack or Checkly. The selected provider reports the protocols, source locations and observation interval it can supply.

## [05]-[COST_AND_RETENTION]

Read observed charges through the selected account and billing scope. Attribute cost through recorded native ownership and report shared, delayed and unattributed amounts. Environment budgets compare the observed period and forecast, keeping estimates and eventual charges distinct. Attribute telemetry ingestion, retention and exceptional cardinality to the responsible service where measured.

Older telemetry and incident history follow their declared retention after a supplier or resource is removed. Removing an environment stops its collectors and owned probes once dependents no longer use them. Retained history has a recorded owner and final disposition.
