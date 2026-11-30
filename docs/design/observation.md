# [OBSERVATION]

Telemetry is a category every environment holds with no row: every app, part, and machine reports, and no consumer writes a collector file, a dashboard, or an alert rule.

## [01]-[TELEMETRY_INSTANCE]

Each environment holds one Collector on each machine and one telemetry instance:

| [INDEX] | [COMPONENT]     | [RUNS]                                             | [SERVES]                                                         |
| :-----: | :-------------- | :------------------------------------------------- | :--------------------------------------------------------------- |
|  [01]   | Collector       | One per machine                                    | OTLP from apps, logs, host and member signals, route probes      |
|  [02]   | VictoriaMetrics | Telemetry instance                                 | Metrics, and the Prometheus query API every rule and panel reads |
|  [03]   | VictoriaLogs    | Telemetry instance                                 | Logs                                                             |
|  [04]   | VictoriaTraces  | Telemetry instance                                 | Traces                                                           |
|  [05]   | `vmalert`       | Telemetry instance                                 | One evaluator of every rule of its environment                   |
|  [06]   | Alertmanager    | Telemetry instance                                 | Groups, silences, and inhibitions, sending to the relay          |
|  [07]   | Grafana         | On demand, `expiring('1h', { renew: 'activity' })` | Dashboards                                                       |

- Telemetry takes one store per signal and ClickHouse holds none: the Victoria stores idle together at a tenth of one ClickHouse's memory
- Telemetry instances sit on a project of their machine's store filesystem, placed by derived placement or by `place(telemetry, { on })`
- Moves of a telemetry instance copy its project's folder while the Collectors' queues hold their records
- Under `scheduling: 'cluster'` each store stays one server on one node, since a store's cluster form is a choice of replication and query
- Each store takes a basic-auth credential from the secret store
- Telemetry's instance holds a Docker network of its own, which its machine's Collector and Grafana join, since no app reaches a store
- Collectors of other machines reach the stores over the tailnet, whose subnet route reaches every container, so a store's credential bounds it
- `grafana.cloud()` in `forms` takes a vendor's stores and viewer under the same rules, naming, and dashboards

## [02]-[DISK]

Each telemetry instance takes a project of its machine's store filesystem, limited to a quarter of its machine's disk and at least 4 GiB, all of a machine that holds nothing else, raised as the machine grows. Store percentages and floors read their project's limit as their filesystem, and a write past it is refused while every other project and the root filesystem stay unchanged.

- VictoriaLogs and VictoriaTraces take `-retention.maxDiskSpaceUsageBytes` of a share of that filesystem
- VictoriaMetrics takes a `-retentionPeriod` derived at each apply from its share and its measured growth
- `-storage.minFreeDiskSpaceBytes` is VictoriaMetrics's floor, and a derived rule fires on the days its share has left
- Each Collector's queue and each container's log take a bounded share of their machine's disk
- `plan` prints each share and each signal's days at the present rate

## [03]-[LOCAL]

On `local` the Collector, the stores, and `vmalert` are development parts of the session:
- `up` or `exec` starts them beside the session's parts, and session end removes them with their volumes kept
- They sit on a project of 1 GiB of the guest's store filesystem
- `vmalert` starts with `-notifier.blackhole` and notifies nobody, since it refuses to start with alerting rules and no notifier
- `vmalert` evaluates one rule file alike in every environment
- Grafana is `expiring('1h', { renew: 'activity' })`, started by `connect telemetry` or an MCP read, its image pulled at that first start

## [04]-[COLLECTOR]

Collector is a distribution the catalog builds with `ocb` and publishes as an image pinned by digest. Its manifest holds the `otlp`, `host_metrics`, `docker_stats`, `journald`, `file_log`, `http_check`, `postgresql`, `redis`, `prometheus`, and `sql_query` receivers, the `memory_limiter`, `filter`, `transform`, `resource`, and `delta_to_cumulative` processors, the `count` connector, the `otlp_http` exporter, and the `file_storage` extension. Built distributions idle at about half the anonymous memory of the contrib image, and contrib publishes no index tag for 0.166.0.

- It runs as one container per machine with the host's root read-only, Docker's socket, and the host's `journalctl` run through `root_path`
- Apps reach it on 4318, and it publishes no host port
- Under `scheduling: 'cluster'` it is a DaemonSet
- Its memory limit is a base and each served process's SDK bound, and a machine that cannot hold it is refused at planning
- Its limit holds every served bound, since a memory limiter refusing at its limit refused producers that caused none

Logs travel by file. Each container's log driver is `json-file` with `max-size` 50 MB and `max-file` 5 as defaults of a log field of the container, `tag` `{{.Name}}`, and `labels` `zirbana.project,zirbana.name`. Each Collector reads `/var/lib/docker/containers` through `file_log`'s `container` operator with `add_metadata_from_filepath: false`, its own container excluded, only containers labelled with its backend kept, `retry_on_failure` on, and its offsets in `file_storage`; under a cluster it reads `/var/log/pods` alike.

- Each exporter holds a persistent sending queue in `file_storage`, retried with no deadline
- Derived rules mark each interval an exporter's queue refused
- Every line arrived once through a store outage and a kill of the Collector in this form
- Full queues with the receiver's retry off lose records, and Alloy on Docker's API lost or repeated lines

## [05]-[APP_SIGNALS]

Engine sets OpenTelemetry's own variables in every app process, beside the `ZIRBANA_` variables that name connection values and settings alone:

| [INDEX] | [VARIABLE]                          | [VALUE]                                 |
| :-----: | :---------------------------------- | :-------------------------------------- |
|  [01]   | `OTEL_EXPORTER_OTLP_ENDPOINT`       | Its machine's Collector                 |
|  [02]   | `OTEL_EXPORTER_OTLP_PROTOCOL`       | `http/protobuf`                         |
|  [03]   | `OTEL_LOGS_EXPORTER`                | `none`                                  |
|  [04]   | `OTEL_ATTRIBUTE_VALUE_LENGTH_LIMIT` | `32768`                                 |
|  [05]   | `OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT`   | `64`                                    |
|  [06]   | `OTEL_SPAN_EVENT_COUNT_LIMIT`       | `16`                                    |
|  [07]   | `OTEL_EVENT_ATTRIBUTE_COUNT_LIMIT`  | `16`                                    |
|  [08]   | `OTEL_PYTHON_LOG_CORRELATION`       | `true`, for `python` alone              |
|  [09]   | `OTEL_NODE_RESOURCE_DETECTORS`      | `env,host,os,process`, for `node` alone |
|  [10]   | `OTEL_SERVICE_NAME`                 | App's name                              |
|  [11]   | `OTEL_RESOURCE_ATTRIBUTES`          | Resource attributes below               |

- Resource attributes: `service.namespace`, `deployment.environment.name`, `service.instance.id`, `service.version`, and `zirbana.process`
- `service.namespace` is the backend, `service.instance.id` the container's or pod's name, and `service.version` the release
- Containers whose `env` states an `OTEL_` name take their own value in place of the engine's
- No SDK reads a prefix, and some SDKs default to gRPC
- Replicas stay apart by `service.instance.id`, and a span's size is unbounded by default
- Values capped at 4 KiB cut a Python stack's last frame, the frame that names its fault

Each base copies the OpenTelemetry Operator's auto-instrumentation layer for `node`, `python`, and `dotnet` into each image and sets its variables, and leaves it out where the app's lockfile names that language's SDK:
- Node takes `--import` of `import-in-the-middle`'s `register-hooks.mjs` before the layer's `register.mjs`, and `--enable-source-maps`
- Source maps give an exception's group its frame in the app's own source
- Python packages of the layer are resolved per app against its lockfile, with only `sitecustomize` ahead of site-packages
- Under `exec` of `local` the engine keeps each layer for this computer's platform in a folder of its own and sets the same variables

## [06]-[MEMBER_SIGNALS]

Each catalog member states its telemetry, since no member but Traefik exposes OTLP and each receiver is the contrib component for its protocol:

| [INDEX] | [MEMBER]     | [GRANTS]                                | [READ_BY]               |
| :-----: | :----------- | :-------------------------------------- | :---------------------- |
|  [01]   | PostgreSQL   | Role with `pg_monitor`                  | `postgresql` receiver   |
|  [02]   | PgBouncer    | `stats_users` entry                     | `pgbouncer_exporter`    |
|  [03]   | Valkey       | ACL user allowed `info` alone           | `redis` receiver        |
|  [04]   | SeaweedFS    | `-metricsPort`, publishing no host port | `prometheus` receiver   |
|  [05]   | Traefik      | OTLP metrics and traces                 | Its machine's Collector |
|  [06]   | Queue tables | None                                    | `sql_query` receiver    |

## [07]-[ALERTS]

Each app's `alerts` is a record of `alert(when, { by, severity })`, `when` one condition or a list that all hold, `by` grouping every condition alike, and `severity` `'issue'` by default or `'page'`. Each condition reads one OpenTelemetry instrument with `where`:

| [INDEX] | [CONDITION]  | [READS]                  | [FIELDS]                   |
| :-----: | :----------- | :----------------------- | :------------------------- |
|  [01]   | `count`      | Counter                  | `over`, `above` or `below` |
|  [02]   | `ratio`      | Counter                  | `over`, `above` or `below` |
|  [03]   | `percentile` | Histogram                | `over`, `above` or `below` |
|  [04]   | `current`    | Gauge or up-down counter | `for`, `above` or `below`  |
|  [05]   | `absent`     | Any instrument           | `over`                     |

- Every rule the engine derives is a condition of the same set
- Engine renders each condition into PromQL over Prometheus naming with suffixes, matching an instrument's name with an optional unit suffix
- VictoriaMetrics and a hosted store take one naming and one promotion list, and one rule file returns equal alerts and labels on each
- Promotion lists hold `service.instance.id` and `zirbana.process` and leave out `service.version`
- Hosted Mimir stores set created-timestamp zero ingestion, without which a new series' `count` differs from VictoriaMetrics's
- `above` and `below` alone cannot state a composite rule, which a list of conditions states
- `objective(instrument, { good, target, window })` is a condition over a counter's share of `good` events, `window` 30 days by default
- Objectives render as multi-window burn-rate rules: `page` where 1 hour and 5 minutes burn at 14.4 times the budget, or 6 hours and 30 minutes at 6
- Severity `issue` where 1 day and 2 hours both burn at 3 times, or 3 days and 6 hours at once, so one objective states four rules and no threshold
- Each routed process takes an availability objective with no row, `good` its answers below 500 and `target` 99.9 percent, which a stated one replaces

Rules the engine derives, each from a statement the definition already holds:

| [INDEX] | [SOURCE]         | [RULES]                                                                                 |
| :-----: | :--------------- | :-------------------------------------------------------------------------------------- |
|  [01]   | Routed process   | Its availability objective; `percentile` 0.99 above the route's `timeout`, 101 left out |
|  [02]   | Worker           | `count` of dead work above 0; `current` of the oldest message past its timeout          |
|  [03]   | Schedule         | `absent` of a slot's completion past its period and a grace of one period               |
|  [04]   | Part member      | Part unreachable; connections above 80 percent; Valkey memory above 90 percent          |
|  [05]   | Machine          | Disk above 85 percent; memory above 90 percent for 10 minutes                           |
|  [06]   | Container        | Memory above 90 percent of its limit; a restart loop                                    |
|  [07]   | Route            | Probe failing twice from outside, severity `page`; certificate under 14 days            |
|  [08]   | Exceptions       | `count` of a group above 0 over 5 minutes where none was seen the day before            |
|  [09]   | Engine's acts    | Failed `apply`                                                                          |
|  [10]   | Telemetry itself | `absent` of a Collector for 5 minutes; enqueue refusals; a Watchdog; under 3 days left  |

- Thresholds are the engine's defaults, the same in every environment, and no row tunes them
- `plan` replays each new or changed rule through `vmalert -replay` over the last 7 days of its store and prints how often it would have fired
- `plan` names each condition over an instrument its store has never held, since such a rule can never fire until a release emits it

Every alert of either severity reaches the relay from Alertmanager. The relay commits it by fingerprint and start time, and opens, assigns, comments on, closes, and reopens one issue per Alertmanager group in the definition's repository through the backend's GitHub App, retrying GitHub from its table. `oncall` of an environment lists destinations, each a vendor module's value (`pagerduty.service`), which receive alerts of severity `page` beside the issue.

- Issues are one destination, while incident state is Alertmanager's notification log and the relay's table
- Closed issues whose alert still fires set a silence until it resolves, and no closed issue reopens on that alert
- Derived inhibitions mute the rules a part or machine outage implies, and one outage opens one issue
- Watchdog rules' heartbeat answers the relay's `hooks.<zone>/health`, which the outside probe reads, and a dead evaluator is seen
- Issues on a public repository hold no stack, message, or label value

## [08]-[PROBES]

Every route is probed every 30 s from every machine's Collector, and from outside its environment:

| [INDEX] | [ZONE]        | [OUTSIDE_PROBE]                                          | [INTERVAL]                   |
| :-----: | :------------ | :------------------------------------------------------- | :--------------------------- |
|  [01]   | At Cloudflare | One Cloudflare Worker per backend on a cron trigger      | Each minute                  |
|  [02]   | Elsewhere     | Scheduled job of the generated workflow on `ubuntu-slim` | 5 minutes public, 30 private |

- Workers probe at most 40 routes an invocation and the rest in turn, their state in one Workers KV key written on a change
- Sixth backends on one Cloudflare account are refused, since an account holds 5 cron triggers
- Each Worker invocation allows 50 subrequests and 6 connections
- Each probe reports a change of state alone, opening or closing an issue through the GitHub App's installation token
- Each probe also reads the relay's `hooks.<zone>/health`, the Watchdog's heartbeat
- GitHub disables a public repository's scheduled workflow after 60 days with no activity, and a disabled workflow runs none of its jobs
- In a public repository the relay enables the probe's workflow again by `PUT /repos/{owner}/{repo}/actions/workflows/{id}/enable`
- `plan` prints each route's interval and the Actions minutes its probe spends

Status page is `status: { subdomain }` of an environment, absent by default, since a public page names a company's routes:
- Under a zone at Cloudflare the probe's Worker serves it from its Workers KV state at `status.<zone>`, so it answers while every machine is down
- Elsewhere the probe's job writes it as static files into a public bucket at the backend's object storage form, answered at that bucket's host
- It lists each route by its host with its state, its days of uptime, and each open issue's title, and no stack, label value, or address of a machine

## [09]-[EXCEPTIONS]

Each exception's group is a hash of service, `exception.type`, and the top frame of app code, function and file. A `transform` processor writes it on each exception span event and each log record holding `exception.type`, from its stack by per-base frame patterns, and on the span too; a Python stack is read from its end. The `count` connector counts events by type and group with the producer's resource, and `delta_to_cumulative` keeps that count cumulative with no `max_streams`.

- Groups first seen fire a rule
- Relay writes a representative event's stack, trace id, and first and last time into the group's issue
- Issues of a public repository hold no stack
- No Sentry protocol enters
- `exceptions` connector defaults made a series per message and merged replicas, where a group by frame gives one per fault and replica

## [10]-[DASHBOARDS]

Grafana reads files the engine writes under `/etc/grafana/provisioning`: datasources of the stores with their credentials, and one dashboard per environment, app, part member, and machine.
- Unused bundled datasource plugins are disabled, which takes Grafana's idle memory under half
- VictoriaLogs's plugin is baked into Grafana's pinned image
- Grafana evaluates no rule
- In every environment Grafana runs `expiring('1h', { renew: 'activity' })`, started by `connect telemetry` or an MCP read
- Starts on its kept volume answer within a second
- Under `grafana.cloud()` the same dashboards are written through Grafana's HTTP API

## [11]-[READING]

One observation interface serves the CLI and the MCP: logs of a name with follow, a named panel as numbers, slow traces of a route, firing alerts, exception groups, retention left, and dashboards.
- Each capability is implemented per form in its store's own query language
- `zirbana logs <name>` and `zirbana connect telemetry` read through it
- Vendor forms are offered only once they implement every capability, since a form missing one leaves a command reading a store that is gone

## [12]-[ENGINE_RECORDS]

Every act of the engine writes its record to the store before it changes anything. It exports that record with its warnings and errors as OTLP log records, its act's id as `trace_id`, to the environment's Collector once one answers, at that act's end or at a later act's start, marking each record delivered.

- Export waits for a Collector's answer, since the first `apply` creates the Collector that would receive its own report
- Each act is one trace, its id the `trace_id`, and each operation one span from its `Request` to its `Outcome`, its address, action, and cause attributes
- Spans are written from journal entries after the fact, so no SDK's live span API enters: the engine records an act before it can export one
- `exec` exports each line of its command as one log record of the same encoding, with its process's resource attributes and its stream
- `deployment` encodes both as `opentelemetry-proto` messages under features `gen-tonic-messages`, `logs`, and `trace`, through `prost`
- It posts them as OTLP/HTTP protobuf through `reqwest`
- `trace` of `opentelemetry-proto` turns on `opentelemetry_sdk`'s, which names `rand` 0.9 beside the workspace's 0.10
- `rand`, `rand_core`, and `rand_chacha` 0.9 are therefore `skip` rows naming `opentelemetry_sdk`, until a release of it takes 0.10
- `opentelemetry-otlp` stays out: its exporter is a live SDK pipeline, where the engine posts finished records itself
