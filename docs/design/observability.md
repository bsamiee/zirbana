# [OBSERVABILITY]

Zirbana samples machines, containers and databases, probes addresses and sends alerts when you run a command for it. Nothing runs unattended: a deployment installs no collector, no schedule and no alert receiver. To watch an environment around the clock, schedule these commands on a computer outside the machines they watch. Apps send their own metrics, logs and traces to the collector you declare, without a Zirbana process in between.

| [INDEX] | [COMMAND]             | [EFFECT]                                                                   |
| :-----: | :-------------------- | :------------------------------------------------------------------------- |
|  [01]   | `metrics`             | Samples an environment once, and keeps or sends the sample when asked      |
|  [02]   | `telemetry query`     | Reads the history on this computer                                         |
|  [03]   | `telemetry serve`     | Receives OTLP into that history and shows it on a page, until interrupted  |
|  [04]   | `telemetry releases`  | Copies the release operations the state still holds into the history       |
|  [05]   | `telemetry probe`     | Checks one address, once or at an interval                                 |
|  [06]   | `telemetry slo`       | Judges stored checks and sends alerts to a webhook                         |
|  [07]   | `telemetry alert`     | Judges the declared limits on stored metrics and sends alerts to a webhook |
|  [08]   | `telemetry retention` | Shows or changes how long the history keeps each signal                    |
|  [09]   | `cost`                | Reads prices, and account charges for the dates you give                   |

## [01]-[SAMPLES]

```sh
zirbana metrics production --retain
```

`metrics` connects to each declared machine over SSH, reads all sources at the same time and installs nothing. Without an environment, it samples this computer.

| [INDEX] | [SOURCE]                    | [MEASURED]                                                                                 |
| :-----: | :-------------------------- | :----------------------------------------------------------------------------------------- |
|  [01]   | Machine                     | CPU, load, memory, swap, disks, filesystems, network and uptime, on Linux also pressure    |
|  [02]   | Containers of the project   | CPU, memory, network, disk, limits, restarts and health. State alone for stopped ones      |
|  [03]   | PostgreSQL in a container   | Connections, oldest transaction and lock wait, WAL, archiving, replication, database sizes |
|  [04]   | PgBouncer                   | Used and idle connections, waiting clients and their longest wait                          |
|  [05]   | Valkey, Redis in containers | Clients, memory, commands, hits, evictions, replication and persistence                    |
|  [06]   | Declared `scrape` endpoint  | Everything it publishes for Prometheus or OpenMetrics                                      |

Managed databases, buckets, queues, streams, routes and daemons are not measured. A proxy or an object store in a container counts as a container alone. When such a service publishes Prometheus metrics, declare its endpoint with `scrape`. The computer that runs `metrics` calls the endpoint directly and not over SSH, so it must reach the address. Samples of this computer leave declared endpoints out.

Each step gets 60 seconds, so one slow machine does not hold up the others. Answers of an endpoint over 16 MiB are refused unless its `scrape` allows more with `maximum`.

### [01.1]-[ABSENT_SAMPLES]

Failed readings never become a zero. When a machine, container, server or endpoint cannot be read, `metrics` prints the cause, keeps everything it could read and exits with status 69.

Only successful readings enter the history. A gap in a series therefore does not tell whether the machine was down, the reading failed or nobody ran the command. Only the output of the run tells them apart, so let your schedule keep it.

## [02]-[HISTORY]

`--retain` stores a sample in `~/.zirbana/store/observations.sqlite3`. Without it, or `--otlp`, `metrics` prints the sample and stores nothing. This file serves all projects of one user on one computer. Teammates and runners each have a history of their own. Name another file with `--history` or `ZIRBANA_OBSERVATIONS`.

```sh
zirbana telemetry query series --environment production --metric system.filesystem.usage --step 5m
zirbana telemetry query errors --namespace shop --since 2026-12-01T00:00:00Z
zirbana telemetry query services --deployment <release> --baseline <earlier-release>
```

Queries cover the last hour and return at most 100 records, unless `--since` and `--limit` say otherwise. The last example compares request times and error rates of both releases, from spans that apps sent to `telemetry serve`. `zirbana state history production` lists release IDs.

Metrics, logs and traces stay for 7 days after their receipt, and probe checks for 90 days. `telemetry retention logs --age 30d` and `telemetry retention --checks 180d` change that. Later writes delete what is older, except a batch that a collector is still owed. The file shrinks with what it holds, and no option bounds it in bytes.

`telemetry serve` accepts OTLP over HTTP and gRPC on `127.0.0.1:4318` and shows the history as a page there. With `--otlp <destination>` it also sends each batch on to the collector that the `OTEL_EXPORTER_OTLP_*` variables of its shell name, every five seconds while it runs. It refuses its own address as collector, which is what `OTEL_EXPORTER_OTLP_ENDPOINT` stands for when it is unset. It asks for no login: with `--bind` on another address, everybody who reaches it can read the history and write to it.

Container output is not in the history. [`logs`](../../cli/README.md) reads it from Docker, which keeps 50 MB for each app container and starts over when that file is full. Send logs to a collector to keep them longer.

### [02.1]-[RELEASES]

`telemetry releases production` writes each release as a trace, with a log record when a change began or ended and a span for each finished one. Trace ID and `deployment.id` are the release ID, which joins them to the signals of the apps. Each change belongs to the release that made it, also after another release took its place or `apply` forgot it, and such a release has no span of its own. Changes outside a release, as by `destroy`, `state repair` or a backup, are not written. `apply` does not write them.

For most addresses, state holds the last request alone. Run the command after each deployment, as a release it has not seen shows only the changes that no later one replaced. Later runs add to a release and take nothing away.

## [03]-[COLLECTOR]

Declare one collector for all environments on `backend`, or another one on an `environment`, which replaces the first as a whole. `metrics`, `logs` and `traces` can each go elsewhere with `otlp`.

```ts
import { environment, machine, otlp, scrape, ssh, telemetry } from 'zirbana';

const host = machine('web', ssh({ host: '203.0.113.7' }));

export const production = environment(
    'production',
    host,
    telemetry('https://otlp.example.com', { headers: { 'x-api-key': 'OTLP_API_KEY' }, logs: otlp('https://logs.example.com/v1/logs') }),
    scrape('https://shop.example.com/metrics', 'storefront'),
);
```

App containers use this address, and so does the computer where you run a command with `--otlp`. Both must reach it. Changing it replaces the containers of every app except `files` with the next `apply`, and runs no task again.

`headers` names, for each request header the collector asks for, the secret that holds its value. `apply` reads the secret from the secret store of the environment and fails before any change when it is missing. Apps receive the headers in `OTEL_EXPORTER_OTLP_HEADERS`. The value is in no plan, state or log, and a changed value replaces the containers as a changed address does. `zirbana up`, `exec` and commands with `--otlp` read the secret from the variable of that name in their shell.

### [03.1]-[APP_SIGNALS]

Processes and tasks receive endpoint and protocol in the standard `OTEL_EXPORTER_OTLP_*` variables, the app name in `OTEL_SERVICE_NAME` and these attributes in `OTEL_RESOURCE_ATTRIBUTES`. An OpenTelemetry SDK in the app has to read them, since Zirbana adds none. The file server of `files` sends no signals and gets none of these variables.

| [INDEX] | [ATTRIBUTE]                   | [VALUE]                                          |
| :-----: | :---------------------------- | :----------------------------------------------- |
|  [01]   | `service.namespace`           | Backend                                          |
|  [02]   | `deployment.environment.name` | Environment                                      |
|  [03]   | `service.name`                | App                                              |
|  [04]   | `service.instance.id`         | Container name, the same from release to release |
|  [05]   | `host.name`                   | Machine as declared                              |
|  [06]   | `zirbana.application`         | App and process, such as `shop.web`              |
|  [07]   | `service.version`             | Release that created the container               |
|  [08]   | `deployment.id`               | Same release                                     |

`metrics` gives the samples of an app container the first six and adds `container.id`, so both join in your collector. Releases that leave a container unchanged also leave its `service.version`.

- `zirbana up` states `local` as environment, and neither machine nor release. Tasks state no machine and no release anywhere
- Without a declared collector, processes receive no `OTEL_EXPORTER_OTLP_*` variable
- Start the exporter of an SDK only when `OTEL_EXPORTER_OTLP_ENDPOINT` is set
- App settings arrive as `ZIRBANA_<KEY>`, so they cannot replace an `OTEL_*` variable or add one

While the collector is away, only the SDK holds the signals of an app, in memory and for as long as it retries. What it drops, or holds when its process ends, is lost.

### [03.2]-[EXPORT]

`metrics --otlp` and `telemetry releases --otlp` store their records in the history and then send them. Compression, certificates and time limit come from the `OTEL_EXPORTER_OTLP_*` variables of your shell, and so do headers that the definition does not state. A declared endpoint wins over the variable.

When the collector is unreachable or refuses your credentials, the command fails and its records wait. The next command with `--otlp` for this environment and the same history file sends them, oldest first.

- Waiting records stay in the history until their collector accepts or refuses them, whatever their age
- Records the collector refuses for good are reported once and never sent again
- `telemetry retention --abandon shop/production` gives up what waits for a collector that is gone, and frees it once its age allows
- Samples stored with `--retain` alone, and what `telemetry serve` received without `--otlp`, are never sent
- `telemetry serve --otlp shop/production` also sends what `metrics --otlp` left waiting for that environment

## [04]-[PROBES_AND_ALERTS]

Definitions hold limits on metrics and no objectives. For an objective you need a probe that keeps running and an evaluation that you schedule, both with the same history file, identity and `--every`.

```sh
zirbana telemetry probe https://shop.example.com --watch \
    --namespace shop --environment production --name storefront --location office
zirbana telemetry slo pages --namespace shop --environment production --name storefront --location office \
    --target 0.999 --window 30d --alert page=0.02:5m:1h --webhook https://alerts.example.com/zirbana
```

Probes check from the computer they run on, so a private route needs one inside its network. They take `http://`, `https://`, `tcp://` and `tls://` addresses and check each minute by default. HTTP answers from 200 to 226 pass and redirects fail, unless `--expect-from` and `--expect-to` name other statuses.

`slo` counts the intervals of its window, 7 days by default. An interval failed when any check in it failed, and is unobserved without a check. The objective is met or missed once the unobserved intervals can no longer change the result, and undetermined until then. When a probe stops, no alert starts or ends, and the objective turns undetermined.

`page=0.02:5m:1h` names a rule `page`. It fires when the failures of the last hour spent more than 2% of the error budget of the whole window, and the last 5 minutes failed at that rate too. At 99.9% over 30 days with a check each minute, one failed check is enough. The rule clears once the last 5 minutes are free of failures.

Webhooks receive a JSON `POST` when an alert starts to fire and when it ends, with `delivery`, `alert`, `firing`, `since`, `through` and `evidence`. Chat and paging services expect a body of their own and need a receiver in between.

- Alerts start and end only while `slo` runs. If you stop its schedule during an incident, the receiver never learns of the end
- State all rules of an objective in one `slo` command, as each run ends the alerts of rules it does not state
- Give each receiver of a probe an objective of its own, such as `pages` and `tickets`. Their alerts stay apart
- Before you rename or drop an objective, run its `slo` once with `--webhook` and without `--alert`, as its alerts otherwise never end
- Without `--webhook`, `slo` prints the state of each rule and records nothing
- Receivers that were away get their notifications from the next `slo`. Answers 400, 413 and 422 refuse a notification for good
- `slo` exits with status 0 for a missed objective and a firing alert, and fails when it cannot deliver a notification

### [04.1]-[LIMITS_ON_METRICS]

```ts
export const production = environment('production', host, alert('disk=above:0.9:10m:3m', 'system.filesystem.utilization'), alert('sampled=absent:15m', 'system.uptime'));
```

```sh
zirbana telemetry alert production --webhook https://alerts.example.com/zirbana
```

`alert` states a rule and the metric it judges. `above` and `below` fire for a series whose samples stayed past the limit for the second duration, while its last sample is younger than the third. `absent` fires for a series that had samples and has had none for its duration. `service` narrows a rule to one service, and `rate` judges the growth of a counter per second.

`telemetry alert` reads the samples of the environment from the history, judges every series of each metric apart and prints one line for each. It evaluates nothing by itself: schedule it after `metrics --retain`, with the same history file. With `--webhook` it records each alert and sends its start and end as `slo` does, and ends the alerts of a rule that the definition no longer states.

- Metric, resource and point attributes tell series apart, without container and release IDs. New releases continue the series of the old one
- `--end host.name=web-2` ends the alerts of every series with that attribute. Without it, `absent` fires for good once a machine is gone
- Ended series return when a run still finds samples of them within the durations of a rule. End them once these have passed
- Rules whose metric has no series print nothing, so look for each rule once after you declare it
- Rules for backups, certificates and replication need metrics that `metrics` does not sample. Set them in your own collector

## [05]-[COST]

`zirbana cost production` lists catalog prices of the machines, disks and hosted databases that the environment declares or still runs, with the quota and reservations of their accounts. Identical machines share a line, which states the price of one. What has no known price is named, such as addresses and gateways. Traffic, buckets and backups are left out without a word. There is no total, and amounts keep the currency of the provider.

```sh
zirbana cost production --billed-from 2026-11-01 --billed-until 2026-12-01
```

With dates, `cost` also reads the charges of the provider accounts behind these machines and those under `retireMachines`. The end date is excluded. Charges cover the whole account with all its environments and projects, and nothing divides them. Accounts that hold only a managed database or a bucket are not read.

- AWS states usage by resource for the last 14 days alone, and by region before that
- DigitalOcean marks its charges as estimated
- Google Cloud returns charges from the billing export to BigQuery that the environment names for the project. BigQuery bills each scan
- Hostinger returns subscriptions with their price and next charge, and no charges of the period

Name the exports by project ID. Projects of one billing account share a table, and the credential of the machines reads it.

```ts
const production = environment('production', web, { billingExports: { shop: 'finance.billing.gcp_billing_export_v1_0A1B2C_3D4E5F_6A7B8C' } });
```

When a price or catalog cannot be read or a statement is incomplete, the command prints the rest and exits with status 69. With dates, that is always the case for Hostinger, and for a Google Cloud project without an export. AWS [bills each page](../../crates/cloud/costs/README.md#02-charges) it returns.

## [06]-[NOT_BUILT]

- Unattended evaluation runs outside the machines it watches and reports its own silence, since silence otherwise looks like health
- Changes of collector send to both until the retention of the old one ends. History stays where it was recorded
- Public status pages show neither internal names nor causes of failure
