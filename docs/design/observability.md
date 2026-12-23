# [OBSERVABILITY]

Metrics, logs, traces and exceptions of everything a definition declares, with the dashboards, objectives and alerts derived from it.

## [01]-[REQUEST]

```ts
environment('production', {
    services: { telemetry: grafana.cloud() },
    objectives: [
        objective(api, { availability: 0.999, window: '30d' }),
        objective(api, { latency: { quantile: 0.99, below: '300ms' } }),
    ],
    notify: { page: pagerduty.service('payments'), ticket: slack.channel('ops') },
});
```

Omitted `telemetry` stores every signal on the environment's machines. Omitted `objectives` give each public route 99.9% availability over 30 days. Omitted `notify` shows alerts in the CLI and dashboard alone, and plans say that no person is told.

## [02]-[COLLECTION]

Machine agents configure one OpenTelemetry Collector on each machine, or a DaemonSet on a cluster:

| [INDEX] | [SOURCE]                 | [READ_BY]                                                                      |
| :-----: | :----------------------- | :----------------------------------------------------------------------------- |
|  [01]   | Apps                     | OTLP on 4318                                                                   |
|  [02]   | Container output         | `file_log` over Docker's `json-file` logs, offsets in `file_storage`           |
|  [03]   | Host and daemons         | `host_metrics`, `journald`, launchd log files                                  |
|  [04]   | PostgreSQL and PgBouncer | Role with `pg_monitor`, a `stats_users` entry                                  |
|  [05]   | Valkey, stores, proxies  | ACL user with `INFO` alone, Prometheus endpoints with no public port           |
|  [06]   | Queues and streams       | Waiting, oldest, running, dead, lag per group, from the `jobs` schema          |
|  [07]   | Hosted services          | CloudWatch, Cloud Monitoring, Azure Monitor or the provider's metrics endpoint |

- Exports pass a persistent queue with no retry deadline, which survives a store outage and a killed Collector
- Files are read, not Docker's log API, which loses and repeats lines across a restart
- Refused or dropped records are a metric with an alert
- `request` and `response` of a `telemetry()` value limit the engine's exports, 64 MiB and 4 MiB unless stated
- Database metrics take the names, units and attributes of the Collector's `postgresql` and `redis` receivers
- PgBouncer's pools take those of `db.client.connection.*`
- Values no published metric holds follow the semantic conventions: seconds and bytes, and a count per state in one metric

Processes receive OpenTelemetry's own variables, and values stated in `env` replace them:

| [INDEX] | [VARIABLE]                    | [VALUE]                                                                                      |
| :-----: | :---------------------------- | :------------------------------------------------------------------------------------------- |
|  [01]   | `OTEL_EXPORTER_OTLP_ENDPOINT` | Collector of the machine                                                                     |
|  [02]   | `OTEL_EXPORTER_OTLP_PROTOCOL` | `http/protobuf`, since some SDKs default to gRPC                                             |
|  [03]   | `OTEL_SERVICE_NAME`           | App and process                                                                              |
|  [04]   | `OTEL_RESOURCE_ATTRIBUTES`    | `service.namespace`, `service.version`, `service.instance.id`, `deployment.environment.name` |

Node, Python and .NET images hold the language's automatic instrumentation unless the app's lockfile has the SDK. Rust and prebuilt images report through eBPF instrumentation where the service value's `ebpf: true` accepts its kernel privileges.

## [03]-[STORES]

| [INDEX] | [VALUE]                       | [METRICS]          | [LOGS]       | [TRACES]       | [RULES]                 |
| :-----: | :---------------------------- | :----------------- | :----------- | :------------- | :---------------------- |
|  [01]   | `selfHosted.victoria()`       | VictoriaMetrics    | VictoriaLogs | VictoriaTraces | `vmalert`, Alertmanager |
|  [02]   | `selfHosted.grafana()`        | Mimir              | Loki         | Tempo          | Mimir ruler             |
|  [03]   | `selfHosted.clickstack()`     | ClickHouse         | ClickHouse   | ClickHouse     | ClickStack              |
|  [04]   | `grafana.cloud()`             | Hosted Mimir       | Hosted Loki  | Hosted Tempo   | Hosted ruler            |
|  [05]   | `datadog()`, `honeycomb()`    | Collector exporter | Same         | Same           | Monitors, triggers      |
|  [06]   | `aws.cloudWatch()`            | OTLP               | OTLP         | OTLP           | CloudWatch alarms       |
|  [07]   | `otlp({ endpoint, headers })` | Any OTLP target    | Same         | Same           | Controller              |

- VictoriaMetrics' family is the default: one binary and one disk limit for each signal, and PromQL rules a hosted Prometheus accepts
- `retention` and `disk` are fields for each signal. Disk is a quarter of the machine's unless stated, limited apart from every database
- Suppliers without an API for rules leave evaluation to the controller, which queries them or a metrics copy
- `zirbana logs`, `metrics` and `traces` read through each supplier's query API. Suppliers without one serve as a second export alone
- Local sessions keep signals in one SQLite file with an age and size limit, and a page shows them

Changing supplier exports to both from the first apply. Former stores stay readable until their retention ends, and queries join both.

## [04]-[OBJECTIVES]

Objectives become burn-rate alerts on paired windows, with the thresholds of Google's SRE workbook for 30 days:

| [INDEX] | [DESTINATION] | [BUDGET_SPENT] | [LONG_WINDOW] | [SHORT_WINDOW] | [BURN_RATE] |
| :-----: | :------------ | :------------- | :------------ | :------------- | :---------- |
|  [01]   | `page`        | 2%             | 1 hour        | 5 minutes      | 14.4        |
|  [02]   | `page`        | 5%             | 6 hours       | 30 minutes     | 6           |
|  [03]   | `ticket`      | 10%            | 3 days        | 6 hours        | 1           |

Release analysis reads the same objective for the new version alone.

## [05]-[ALERTS]

| [INDEX] | [DECLARED]      | [ALERT]                                                                                 | [DESTINATION] |
| :-----: | :-------------- | :-------------------------------------------------------------------------------------- | :------------ |
|  [01]   | Route           | Outside probe fails twice, certificate past its renewal time                            | `page`        |
|  [02]   | Queue, schedule | Dead letters, oldest job past ten leases, missed due time                               | `ticket`      |
|  [03]   | Database        | Unreachable, connections near the limit, replica lag, WAL held by a slot                | `page`        |
|  [04]   | Backup          | Late copy, late verified restore                                                        | `page`        |
|  [05]   | Machine, volume | Unreachable, days of disk left from measured growth                                     | `page`        |
|  [06]   | Process         | Restart loop, memory near its limit                                                     | `ticket`      |
|  [07]   | Release         | Exception group first seen in the running version                                       | `ticket`      |
|  [08]   | Telemetry       | Collector silent, records refused, evaluator's heartbeat missed outside the environment | `page`        |

```ts
const checkout = alert('checkout failures', {
    when: ratio('checkout.attempts', { where: { result: 'failed' }, over: '10m', above: 0.05 }),
    to: 'page',
});
```

Conditions are `count`, `ratio`, `percentile`, `current` and `absent` over an OpenTelemetry instrument:
- Stated rules with a derived rule's name replace it
- Plans replay new rules over stored history, print when they would have fired, and name an instrument never seen
- Outages mute the alerts they imply, and one group is one incident that is updated and resolved
- Exceptions group by service, type and top frame of the app's own code, through source maps for Node
- Destinations are PagerDuty, incident.io, Slack, Microsoft Teams, email, a webhook, or issues of the code host
- Failed deliveries retry from the controller's store and appear in `zirbana plan`

## [06]-[PROBES]

Every route is requested each 30 seconds from each machine and each minute from outside the environment. HTTP routes request their path, TCP routes finish a TLS handshake.

Outside probes come from `probes` under `services`: `selfHosted.gatus({ on })` on a machine of another environment, `aws.route53HealthChecks()`, `google.uptimeChecks()`, `azure.availabilityTests()`, `betterStack()` or `checkly()`. Plans warn when none runs outside. `statusPage: { host }` publishes route state and uptime from the probe's side, with no machine name or error text.

## [07]-[DASHBOARDS_AND_COST]

- Dashboards for the environment, each app, service and machine are Grafana files or the supplier's own, and hand edits are drift
- Releases, moves, restores and rotations appear as annotations, and each engine operation is a span of its run's trace
- Charges are read daily from Cost Explorer, Cloud Billing export, Cost Management or invoices, and assigned to apps by owner tag
- `budget: { usd: 2000, per: '30d' }` of an environment alerts when the period's forecast passes it
- Telemetry's own ingestion appears as cost and bytes for each app, with the metric label that has the most series
