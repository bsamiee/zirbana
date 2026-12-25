# [OBSERVABILITY]

Zirbana samples machines, containers and databases, probes addresses and sends alerts when you run a command for it. Nothing runs unattended: a deployment installs no collector, no schedule and no alert receiver. To watch an environment around the clock, schedule these commands on a computer outside the machines they watch. Apps send their own metrics, logs and traces to the collector you declare, without a Zirbana process in between.

| [INDEX] | [COMMAND]             | [EFFECT]                                                                  |
| :-----: | :-------------------- | :------------------------------------------------------------------------ |
|  [01]   | `metrics`             | Samples an environment once, and keeps or sends the sample when asked     |
|  [02]   | `telemetry query`     | Reads the history on this computer                                        |
|  [03]   | `telemetry serve`     | Receives OTLP into that history and shows it on a page, until interrupted |
|  [04]   | `telemetry releases`  | Copies release operations from the state into the history                 |
|  [05]   | `telemetry probe`     | Checks one address, once or at an interval                                |
|  [06]   | `telemetry slo`       | Judges stored checks and sends alerts to a webhook                        |
|  [07]   | `telemetry retention` | Shows or changes how long the history keeps each signal                   |
|  [08]   | `cost`                | Reads prices, and account charges for the dates you give                  |

Rust programs without a Zirbana project use the [telemetry](../../crates/observability/telemetry/README.md) and [monitoring](../../crates/observability/monitoring/README.md) packages.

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

Each step gets 60 seconds, so one slow machine does not hold up the others. A `timeout` in the definition or `--timeout` limits the whole command. Scrapes can set a `timeout` of their own, and refuse answers over 16 MiB unless `maximum` allows more.

### [01.1]-[ABSENT_SAMPLES]

Failed readings never become a zero. When a machine, container, server or endpoint cannot be read, `metrics` prints the cause, keeps everything it could read and exits with status 69. When a machine lacks a single fact, such as pressure on a kernel without it, that metric is left out with status 0, and `--json` names the reason.

Only successful readings enter the history. A gap in a series therefore does not tell whether the machine was down, the reading failed or nobody ran the command. The output of the run is the only place that tells them apart, so let your schedule keep it.

## [02]-[HISTORY]

`--retain` stores a sample in `~/.zirbana/store/observations.sqlite3`. Without it, or `--otlp`, `metrics` prints the sample and stores nothing. This file serves all projects of one user on one computer. It is not part of the deployment state, so teammates and runners each have a history of their own. Name another file with `--history` or `ZIRBANA_OBSERVATIONS`.

```sh
zirbana telemetry query series --environment production --metric system.filesystem.usage --step 5m
zirbana telemetry query errors --namespace shop --since 2026-12-01T00:00:00Z
zirbana telemetry query services --deployment <release> --baseline <earlier-release>
```

Queries cover the last hour and return at most 100 records, unless `--since` and `--limit` say otherwise. The last example compares request times and error rates of both releases, from spans that apps sent to `telemetry serve`. `zirbana state history production` lists release IDs.

Metrics, logs and traces stay for 7 days after their receipt, and probe checks for 90 days. `telemetry retention logs --age 30d` and `telemetry retention --checks 180d` change that. Later writes delete what is older.

`telemetry serve` accepts OTLP over HTTP and gRPC on `127.0.0.1:4318` and shows the history as a page there. It asks for no login: with `--bind` on another address, everybody who reaches it can read the history and write to it. It forwards nothing.

Container output is not in the history. [`logs`](../../cli/README.md) reads it from Docker, which keeps 50 MB for each app container and starts over when that file is full. Send logs to a collector to keep them longer.

### [02.1]-[RELEASES]

`telemetry releases production` writes each release as a trace, with a log record when a change began or ended and a span for each finished one. Trace ID and `deployment.id` are the release ID, which joins them to the signals of the apps. `apply` does not write them.

For most addresses, state holds the last request alone. Run the command after each deployment, as a release it has not seen shows only the changes that no later one replaced. Later runs add to a release and take nothing away.

## [03]-[COLLECTOR]

Declare one collector for all environments on `backend`, or another one on an `environment`, which replaces the first as a whole. `metrics`, `logs` and `traces` can each go elsewhere with `otlp`.

```ts
import { environment, machine, otlp, scrape, ssh, telemetry } from 'zirbana';

const host = machine('web', ssh({ host: '203.0.113.7' }));

export const production = environment(
    'production',
    host,
    telemetry('https://otlp.example.com', { logs: otlp('https://logs.example.com/v1/logs') }),
    scrape('https://shop.example.com/metrics', 'storefront'),
);
```

App containers use this address, and so does the computer where you run a command with `--otlp`. Both must reach it. Changing it replaces the containers of every app with the next `apply`.

### [03.1]-[APP_SIGNALS]

Processes of a named environment receive endpoint and protocol in the standard `OTEL_EXPORTER_OTLP_*` variables, the app name in `OTEL_SERVICE_NAME` and these attributes in `OTEL_RESOURCE_ATTRIBUTES`. An OpenTelemetry SDK in the app has to read them, since Zirbana adds none.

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

`metrics` gives the samples of an app container the first six and adds `container.id`, so both join in your collector. Other containers have their container name as `service.name`, and machines have none. Releases that leave a container unchanged also leave its `service.version`.

- Tasks and the processes of `zirbana up` receive none of these variables
- `zirbana exec` passes the collector of the backend and the first four attributes
- Without a declared collector, processes receive no `OTEL_EXPORTER_OTLP_*` variable
- Start the exporter of an SDK only when `OTEL_EXPORTER_OTLP_ENDPOINT` is set. Most otherwise send to their own container, where nothing listens
- App settings arrive as `ZIRBANA_<KEY>`, so they cannot replace an `OTEL_*` variable or add one
- For a collector with a login, declare a `secret()` setting and pass it to the exporter in app code

While the collector is away, only the SDK holds the signals of an app, in memory and for as long as it retries. Zirbana keeps no copy. What the SDK drops, or holds when its process ends, is lost.

### [03.2]-[EXPORT]

`metrics --otlp` and `telemetry releases --otlp` store their records in the history and then send them. Credentials, compression, certificates and time limit come from the `OTEL_EXPORTER_OTLP_*` variables of your shell, such as `OTEL_EXPORTER_OTLP_HEADERS`. A declared endpoint wins over the variable.

When the collector is unreachable or refuses your credentials, the command fails and its records wait. Nothing retries them in between. The next command with `--otlp` for this environment and the same history file sends them, oldest first.

- Waiting records outlive the retention while runs with `--otlp` continue. After a longer pause, other writes can delete them unsent
- Records the collector refuses for good are reported once and never sent again
- Commands that stop between the reply and its record send that batch twice
- Samples stored with `--retain` alone, and what `telemetry serve` received, are never sent

## [04]-[PROBES_AND_ALERTS]

Definitions hold no alerts. You need a probe that keeps running and an evaluation that you schedule, both with the same history file, identity and `--every`.

```sh
zirbana telemetry probe https://shop.example.com --watch \
    --namespace shop --environment production --name storefront --location office
zirbana telemetry slo pages --namespace shop --environment production --name storefront --location office \
    --target 0.999 --window 30d --alert page=0.02:5m:1h --webhook https://alerts.example.com/zirbana
```

Probes check from the computer they run on, so a private route needs one inside its network. They take `http://`, `https://`, `tcp://` and `tls://` addresses and check each minute by default. HTTP answers from 200 to 226 pass and redirects fail, unless `--expect-from` and `--expect-to` name other statuses.

`slo` counts the intervals of its window, 7 days by default. An interval failed when any check in it failed, and is unobserved without a check. The objective is met or missed once the unobserved intervals can no longer change the result, and undetermined until then. When a probe stops, no alert fires, and the objective turns undetermined.

`page=0.02:5m:1h` names a rule `page`. It fires when the failures of the last hour spent more than 2% of the error budget of the whole window, and the last 5 minutes failed at that rate too. At 99.9% over 30 days with a check each minute, one failed check is enough. The rule clears once the last 5 minutes are free of failures.

Webhooks receive a JSON `POST` when an alert starts to fire and when it ends, with `delivery`, `alert`, `firing`, `since`, `through` and `evidence`. Chat and paging services expect a body of their own and need a receiver in between.

- Alerts start and end only while `slo` runs. If you stop its schedule during an incident, the receiver never learns of the end
- Undetermined evidence leaves an alert as it was
- Leaving a rule out of the next `slo` of the same objective ends its alert. Changing its numbers or the webhook address continues it
- Objectives with other names keep their alerts and receivers apart, such as `pages` and `tickets` for one probe
- Before you rename or drop an objective, run its `slo` once with `--webhook` and without `--alert`. Its receiver otherwise never learns of the end
- Without `--webhook`, `slo` prints the state of each rule and records nothing
- Receivers that were away get their notifications from the next `slo`. Answers 400, 413 and 422 refuse a notification for good
- `slo` exits with status 0 for a missed objective and a firing alert, and fails when it cannot deliver a notification

No command alerts on metrics. Rust programs can evaluate limits on stored series with `ThresholdRule` of the [monitoring package](../../crates/observability/monitoring/README.md#03-alerts). Set rules for disks, backups, certificates and replication in your own collector.

## [05]-[COST]

`zirbana cost production` lists catalog prices of the machines and hosted databases that the environment declares or still runs, with the quota and reservations of their accounts. Identical machines share a line, which states the price of one. It names what has no known price, such as disks, snapshots, addresses and gateways, what does not exist yet, and what is `existing` and paid for elsewhere. Traffic, buckets and backups are left out. There is no total, and amounts keep the currency of the provider.

```sh
zirbana cost production --billed-from 2026-11-01 --billed-until 2026-12-01
```

With dates, `cost` also reads the charges of the provider accounts behind these machines and those under `retireMachines`. The end date is excluded. Charges cover the whole account with all its environments and projects, and nothing divides them. Accounts that hold only a managed database or a bucket are not read.

| [INDEX] | [PROVIDER]   | [REPORT]                                                                               |
| :-----: | :----------- | :------------------------------------------------------------------------------------- |
|  [01]   | AWS          | Usage by resource for the last 14 days and by region before, taxes, fees and credits   |
|  [02]   | Azure        | Charges of the subscription by resource                                                |
|  [03]   | DigitalOcean | Charges by product and region, marked as estimated, with the balance                   |
|  [04]   | Google Cloud | Whether billing is enabled. No charges, as a definition cannot name the billing export |
|  [05]   | Hostinger    | Subscriptions with their price and next charge, without charges of the period          |

When a price or catalog cannot be read or a statement is incomplete, the command prints the rest and exits with status 69. With dates, that is always the case for Google Cloud and Hostinger. AWS [bills each page](../../crates/cloud/costs/README.md#02-charges) it returns.

## [06]-[NOT_BUILT]

- Unattended evaluation runs outside the machines it watches and reports its own silence, since silence otherwise looks like health
- Alerts on routes, disks, backups and dead letters derive from the definition. Without a receiver they appear in inspection
- Changes of collector send to both until the retention of the old one ends. History stays where it was recorded
- Public status pages show neither internal names nor causes of failure
