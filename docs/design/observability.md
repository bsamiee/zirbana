# [OBSERVABILITY]

`metrics` samples a system once. `telemetry` receives and queries metrics, logs and traces, and runs probes and evaluations on demand. For continuous operation, declare collection and monitoring in an environment, then apply it. Use the telemetry dashboard to investigate signals and `alert list` to read incidents.

## [01]-[SAMPLES]

```sh
zirbana metrics production --retain
```

`metrics production` samples machines in parallel over SSH and reaches hosted PostgreSQL through a machine in the environment. Each sampling step gets up to 60 seconds. The computer running the command contacts declared `scrape` endpoints directly. Omit the environment to sample only this computer.

| [INDEX] | [SOURCE]                   | [MEASUREMENTS]                                                                                       |
| :-----: | :------------------------- | :--------------------------------------------------------------------------------------------------- |
|  [01]   | Machine                    | CPU, memory, swap, load, disks, filesystems, network, uptime and Linux pressure                      |
|  [02]   | Project container          | CPU, memory, network, disk, limits, restarts and health. Stopped containers report state             |
|  [03]   | PostgreSQL container       | Connections, oldest transaction and lock wait, WAL, replication, archives, recovery point age, sizes |
|  [04]   | PgBouncer                  | Used and idle connections, waiting clients and longest wait                                          |
|  [05]   | Valkey or Redis container  | Clients, memory, commands, hits, evictions, replication and persistence                              |
|  [06]   | Queues and streams         | Queue state, consumer lag and outbox backlog from PostgreSQL                                         |
|  [07]   | Hosted PostgreSQL          | Database statistics over the recorded connection                                                     |
|  [08]   | Daemons                    | Supervisor activity and restart count when available                                                 |
|  [09]   | Ingress                    | Loaded routes, requests, server errors, latency histograms and certificate expiry                    |
|  [10]   | Declared `scrape` endpoint | Prometheus or OpenMetrics series                                                                     |

Names and units follow the [semantic conventions](https://opentelemetry.io/docs/specs/semconv/) of OpenTelemetry in version 1.46 where those have one. Databases take the names of the OpenTelemetry Collector.

Use `scrape` for other services that publish metrics. Native histograms of Prometheus arrive with every bucket when the service answers in protobuf. Endpoints can share a service name when each has a distinct `instance`. It defaults to the host, port and path. An explicit name keeps the series identifiable when the URL changes. The response limit `maximum` defaults to 16 MiB. Each scrape uses its own `timeout`, then the backend's, then one minute.

`route.up` reports whether the ingress proxy loaded the route. Use a probe to measure reachability. Histograms hold the request times of a route in seconds, and with them its counts:

| [INDEX] | [HISTOGRAM]                    | [REQUESTS]                                                                                 |
| :-----: | :----------------------------- | :----------------------------------------------------------------------------------------- |
|  [01]   | `http.server.request.duration` | All that visitors sent, with those the proxy answered itself because no backend was up     |
|  [02]   | `http.client.request.duration` | Those the proxy forwarded, by `deployment.id`, also while releases share a route by weight |

Neighbouring buckets lie 19% apart. `route.requests` and `route.errors` count the requests of visitors and their failures for `alert`: HTTP 5xx, and the gRPC statuses `DEADLINE_EXCEEDED`, `UNIMPLEMENTED`, `INTERNAL`, `UNAVAILABLE` and `DATA_LOSS`. gRPC requests carry `rpc.response.status_code` in place of the HTTP status, where the proxy saw one. The proxy is read and does not push, as its OTLP exporter keeps the series of every former release until it restarts and merges what exceeds 2,000.

### [01.1]-[ABSENT_SAMPLES]

`metrics` reports failed reads and rejected metric families, keeps successful readings and exits with status 69 for a partial sample. The retained `collection.success` series records 1 for success and 0 for a failed or partial attempt. `collection.source` names the source. Readings of a database server also carry `db.system.name`, which is `postgresql`, `valkey` or `redis`. Failure logs use `collection.failed`.

Each machine has one `host` reading at the time of the attempt, also when nobody reached the machine. When the history refuses a sample, it stores that reading as failed in place of the sample.

Failed reads leave the last successful value at its original timestamp. Compare its age with the latest attempt. A gap in both can mean the collector itself stopped.

## [02]-[HISTORY]

`metrics` prints the sample. Add `--retain` or `--otlp` to save it in `~/.zirbana/store/observations.sqlite3`, shared by one user's projects on this computer. Choose another file with `--history` or `ZIRBANA_OBSERVATIONS`. The flag takes precedence.

```sh
zirbana telemetry query series --environment production --metric system.filesystem.usage --step 5m
zirbana telemetry query series --shared production --service storefront --instance east
zirbana telemetry query routes --shared production --route / --deployment <release> --baseline <earlier-release>
zirbana telemetry query errors --shared production --since 2026-12-01T00:00:00Z
zirbana telemetry query services --shared production --deployment <release> --baseline <earlier-release>
zirbana telemetry query releases --shared production --target app:api/process:web --service api --process web --deployment <release> --baseline <earlier-release>
zirbana telemetry query copies --shared production --service api --process web --metric container.cpu.time --since <5-minutes-ago>
zirbana telemetry query batches --shared production --signal logs --event collection.failed --attribute collection.source=host
```

`--environment` filters records in the selected history. `--shared production` queries the [shared receiver](#033-continuous_collection) directly at its declared URL. For historical queries, the backend and environment become the default filters. History defaults to the last hour and 100 records. Set `--since`, `--until` and `--limit` to change the range. Use `--before` with a batch sequence to read earlier batches.

`errors` names the latest trace of each failure. `telemetry query traces --trace <id>` then shows that request in every service, with the exceptions and logs at the span they belong to, whatever its age. The dashboard opens it at `/?trace=<id>`. Give `errors` a `--deployment` and a `--baseline` to see which exceptions are new. Add `--follow` to keep reporting what arrives in the selected history.

Use `zirbana state history production` for release IDs. Compare `--deployment` with `--baseline` over a range covering both releases. The dashboard and CLI compare request counts, p50, p95, p99 and error rates by source.

- `routes` groups histograms of the proxy and of apps by host, path and method
- `services` uses retained application spans. Sampling by the app can make these counts smaller than the proxy's
- `releases` shows requests, latencies and restarts of each release by period
- `copies` shows the latest value and rate of a metric for each container, and the containers without one

`routes` reads the client histogram when you name a `--deployment`, and the server histogram otherwise. Set `--route` to an exact path or a host and path such as `shop.example.com/`. A percentile shows its estimate with the bounds of its bucket. Use `batches --metric http.server.request.duration --json` for the buckets. gRPC calls whose status the proxy did not see count as unknown, beside those that failed. Traefik states them as `UNKNOWN`, so a call that ended with this status counts as unknown when the proxy reports it, and as failed when the app does.

When samples of the same series share a timestamp, `routes` uses the latest receipt time, then the highest batch sequence. For a cumulative histogram already running at the start of the range, include at least 2 readings to measure growth. A series that appears beside others of its route starts at zero, so the first failure of a release counts. `routes` treats a new start time between readings or a decrease in any bucket count as a reset. Correcting the start time to an instant before both readings preserves the increase.

`releases` tells a release nobody read, which has no periods, from one without requests. It takes the requests from the proxy, from histograms of the app or from its spans, whichever has any in this order. `--target` names the workload behind the routes, and `--step` the length of a period, a minute by default. Without `--deployment`, the report has what visitors got from all releases together, with the requests the proxy refused itself.

`--event` and `--attribute` find log records by their event name and attributes through an index, so they are quick over any range.

Metrics, logs and traces default to seven days from receipt. Probe results default to 90 days from their start. Change the limits in the selected file with `telemetry retention --keep logs=30d --keep checks=180d`. Expiry removes batches even when export is pending.

`zirbana telemetry serve` opens a receiver at `127.0.0.1:4318` by default. It accepts OTLP over HTTP and gRPC, serves the dashboard at `/`, exposes receiver metrics at `/metrics` and answers `/query/{kind}`. Keep the listener private when changing `--bind`. Anyone who can reach it can submit and read signals.

Receiver acknowledgments follow a batch's SQLite commit. The receiver allows eight concurrent writes and eight queries, a ten-second deadline and 64 MiB per request before and after decompression. Set `--in-flight`, `--request-timeout` and `--request-bytes` on `telemetry serve` to change those limits.

[`logs`](../../cli/README.md#013-running_system) reads current container output from Docker. For a replaced container, use `telemetry query batches --shared production --signal logs --service shop --deployment <release>` when the journal collector or the application sent those logs.

### [02.1]-[RELEASES]

`telemetry releases production` imports release operations from deployment state. The release ID becomes the trace ID and `deployment.id`. A finished release has `deployment.status`. A request contributes a log and, once finished, a span under the release that made it. The import skips requests outside releases.

Most addresses retain only their latest request in deployment state. Import after each deployment to preserve request history before later changes replace it. Later imports add newly observed records. With `--otlp`, a destination added later also gets the records that the history kept of each release still in deployment state. Use the release ID for telemetry queries. To [follow or resume an interrupted deployment](releases.md#03-interruption), keep the run ID from the progress events.

### [02.2]-[SESSIONS]

`up` and `exec` store what local apps report without a declaration. The background process of a [session](development.md#01-sessions) receives it and writes to `~/.zirbana/store/observations.sqlite3` for all your checkouts. An `exec` that needs no container opens no session, so what its command reports is not stored.

`up` shows what the processes of the checkout print, and each exception with a link to its trace. It includes processes another `up` started, and exceptions of a command that `exec` runs in place of a process.

```text
app:api/process:web raised TypeError: fetch failed in charge payments.ts http://127.0.0.1:4318/?trace=5b8aa5a2d2c872e8321cf37308d69df2
```

Exceptions come from spans, log records, printed lines of JSON and the stack traces that Python, Node, .NET and Rust print. When the same trace reports one twice, `up` shows it once.

```sh
zirbana telemetry query errors --checkout shop-1ea034288973
zirbana telemetry query traces --trace <id>
zirbana telemetry query batches --signal logs --process web --follow
```

- Its receiver and dashboard listen on `127.0.0.1:4318`, or on another port when a program holds that one
- Containers reach it at `http://telemetry.internal:4318`
- Traces, metrics and logs need an OpenTelemetry SDK in the app, whose exporter reads `OTEL_EXPORTER_OTLP_ENDPOINT`
- Spans leave the app after one second and metrics every ten seconds
- Output of containers needs no SDK, also for services and containers of `local`
- Lines of JSON keep the severity, trace and exception they state
- Services and containers that outlast a session keep printing. The next session stores what Docker still has of those lines
- Declared `telemetry` stays in effect. Sessions then store the output of those containers alone
- OTLP endpoints in an app's `env` stay in effect for the signals they name. The session receives the others
- Sessions always write to this file. `--history` and `ZIRBANA_OBSERVATIONS` choose what other commands read

After the last session, open the same history with `zirbana telemetry serve`.

## [03]-[COLLECTOR]

Declare an external `telemetry` destination on `backend` or replace it for one environment. OTLP defaults to HTTP with binary protobuf. The exporter appends each signal path to the base URL. An `otlp` override takes the complete URL for one signal.

```ts
import { environment, machine, otlp, scrape, ssh, telemetry } from 'zirbana';

const host = machine('web', ssh('203.0.113.7'));
export const production = environment(
    'production',
    host,
    telemetry('https://otlp.example.com', {
        headers: { 'x-api-key': 'OTLP_API_KEY' },
        logs: otlp('https://logs.example.com/v1/logs'),
    }),
    scrape('https://east.example.com/metrics', 'storefront', { instance: 'east' }),
    scrape('https://west.example.com/metrics', 'storefront', { instance: 'west' }),
);
```

Each header names an [application secret](security.md#011-sources). Apps that export directly receive the values in `OTEL_EXPORTER_OTLP_HEADERS`. Changing app exporter settings or those values replaces affected containers on `apply`. With a shared receiver, apps send to its URL and only that receiver needs the external headers. The engine's `request` and `response` limits default to 64 MiB and 4 MiB.

### [03.1]-[APP_SIGNALS]

Processes and tasks receive `OTEL_SERVICE_NAME` and `OTEL_RESOURCE_ATTRIBUTES`. A declared collector or a local [session](#022-sessions) adds `OTEL_EXPORTER_OTLP_*` variables. Applications need an OpenTelemetry SDK or exporter to send signals. File servers created with `files` receive neither the variables nor an exporter.

| [INDEX] | [ATTRIBUTE]                   | [VALUE]                                                         |
| :-----: | :---------------------------- | :-------------------------------------------------------------- |
|  [01]   | `service.namespace`           | Backend                                                         |
|  [02]   | `deployment.environment.name` | Environment, `local` in a checkout                              |
|  [03]   | `zirbana.checkout`            | Folder and digest of a checkout, such as `shop-1ea034288973`    |
|  [04]   | `session.id`                  | Local session                                                   |
|  [05]   | `service.name`                | App                                                             |
|  [06]   | `zirbana.process`             | Process of the app, such as `web`                               |
|  [07]   | `container.name`              | Container name                                                  |
|  [08]   | `service.instance.id`         | Container name, or app and process ID of a command under `exec` |
|  [09]   | `host.name`                   | Declared machine                                                |
|  [10]   | `service.version`             | Release or local revision that created the container            |
|  [11]   | `deployment.id`               | Release or local revision that created the container            |

Tasks of an environment omit machine and release, and local processes omit the machine. A local revision names the captured files a container started from. An edit that leaves an app alone keeps its container and that revision. Container metrics carry the workload identity and `container.id`. An unchanged container keeps its original version. Until the receiver accepts app signals, buffering and retries depend on the app's exporter.

### [03.2]-[EXPORT]

`metrics --otlp` and `telemetry releases --otlp` retain records before sending them. They use the shared stores when present, then `telemetry`, then the exporter environment. Declared headers use the application secret source. Exporter settings such as timeout, compression and certificates come from `OTEL_EXPORTER_OTLP_*` in the command environment.

`telemetry serve --otlp shop/production` forwards incoming batches to the collector in its own `OTEL_EXPORTER_OTLP_*` settings. Choose a collector outside this listener. Every five seconds it retries pending work in the same file for that destination name, including exports from commands. Changing the URL under the same name sends outstanding batches to the new URL.

Temporary failures leave batches for the next export to that name, oldest first per signal. A permanent refusal ends retries. A lost response can repeat a batch. The shared receiver recognizes it by its content while it retains the batch. A shared store has the name `shop/production/<machine>` there. Use `telemetry retention --abandon shop/production` to stop retrying a removed destination in this file.

```sh
zirbana telemetry query exports --shared production --signal logs
```

`exports` shows current outbound queues in one store. With `--shared`, it reads the receiver's queues, whoever sent the batches. Each sending machine keeps its own queues. Collectors have a queue for each store. The report gives pending batches and bytes, how many of them are history, drops, refusals, the oldest pending receipt, last attempt, next availability and failure. `--signal`, the origin and the period choose the batches that count, and `--follow` reports a queue whenever something new waits in it.

### [03.3]-[CONTINUOUS_COLLECTION]

Each declaration that reads observations installs the systemd service `monitor` on every machine with the next `apply`: `collection`, `monitoring`, a metric `alert`, an `alertReceiver`, an `objective` over requests, `limits` of a [rollout](releases.md#012-rollouts), and a range of copies that follows CPU, memory or requests. The service collects observations and, where alerts are evaluated, delivers them. An `objective` over a probe alone installs it on the machine that probes. Declaring only `telemetry` or `scrape` leaves sampling to the caller.

```ts
export const production = environment(
    'production',
    host,
    collection(observationStore(host, '10.20.0.4:4318', 'http://10.20.0.4:4318'), {
        every: '1m',
        keep: { logs: { age: '30d', size: '2 GiB', backlog: '512 MiB' } },
    }),
);
```

By default each service samples its machine and workloads every minute. Samples, alerts and deliveries are in the project's `observations.sqlite3` on that machine. Shared stores scrape the declared Prometheus endpoints. Without one, the first machine in declaration order scrapes them.

`observationStore` names a host, its listen address and a private URL reachable by app containers, collecting machines and operators. The receiver combines local and incoming records for the dashboard and query API. It forwards to `telemetry` when configured. Without a shared store, each collector exports directly to `telemetry` or keeps only its own history.

Declare a store on a second machine to keep the history when the first is lost:

```ts
collection(observationStore(east, '10.20.0.4:4318', 'http://10.20.0.4:4318'), observationStore(west, '10.20.0.5:4318', 'http://10.20.0.5:4318'))
```

- Collectors deliver everything to all stores, so each has the whole history
- Commands with `--shared` ask the first store in declaration order, and the next one when it does not answer
- Apps send to the store on their own machine, else to the first one, which passes their signals on to the others
- While that store is away, the exporter of the app decides what is kept
- `telemetry` gets each batch from one store: the first that was in service when the batch was sent
- Collecting machines that become a store leave to the former one what it took, and send what it hands back
- When no store answered for a time, those that come back together can each pass on what waited, so `telemetry` gets it twice
- Declared Prometheus endpoints are read by the first store in service
- If the port of a store is taken, it tries again every five seconds. Its machine collects, evaluates and delivers alerts meanwhile
- What the first store took and had not passed on to `telemetry` when it was lost stays on its disk until it is back. The other stores have it

Collectors read project container output and supervised service logs from the system journal. Lines of JSON keep the severity, trace and exception they state. A line of a daemon that states no severity takes the priority of its journal entry. Collectors start at the log retention horizon, commit the cursor with the records and resume after it on restart. Where the journal has dropped entries before their collection, a `collection.failed` log marks the gap. An entry too large for the history leaves an error of its program in its place, and collection goes on behind it.

Set `collection.keep` per signal on each machine, including the shared receiver. `size` limits compressed payload bytes, including pending batches. SQLite indexes and other overhead take additional space. Stores refuse individual batches larger than the limit. After removing expired batches, each store enforces `size` by dropping batches in order of receipt. Lower batch sequences expire first on a tie.

`backlog` caps compressed bytes awaiting export for each signal and destination at 256 MiB by default. When the queue for an external receiver exceeds that limit, it drops the deliveries of the oldest batches first. Outages can leave gaps downstream. For a shared store, those batches move from the queue to the history it is still to get. Dropped batches remain queryable until history limits remove them.

Each store has an ID and names it in every answer. A collector that meets a store for the first time sends new batches first, then its retained history from the newest batch backwards. This covers a new shared receiver, a store that moves to another host, and a machine that was replaced under its name and answers with an empty store. Changing only the URL on the same host leaves completed deliveries alone.

For batches with the same signal and ID, the receiver compares receipt times at the source. Copies with an earlier source time cannot replace a correction, even when both times are ahead of the receiver's clock. Live batches age from first receipt at the receiver. Historical copies skip onward export and age from the earlier of the sending store's receipt and arrival at the new receiver. A live batch that arrives again is kept once, from its last arrival.

Keep the former receiver running as a collector so it can send its history and pending batches to the new receiver. With `telemetry` configured, the new receiver can finish an export the former receiver still owes, even when the new host already holds the batch. Each collector keeps receipts for completed external exports while it retains the batch. When the former receiver was lost, the new one gets what each collector retained. Signals that apps sent to the lost receiver alone are lost with it.

On the former host, use `telemetry query exports --history <path>` with the project's `observations.sqlite3` to see batches still waiting there. The new receiver has everything once no sender has any pending. Its `--shared` report covers its own queues.

What waits for a shared store that left the declaration goes to the first one declared in its place, which passes it on. While none is declared, it goes to the external receiver, or to the former store where there is neither. Removing `telemetry` abandons outstanding exports to it. Machines learn a new declaration one after another. A new store listens only once it knows its role and the external receiver, so batches wait with their senders until then. To stop all collection and monitoring, remove the declarations that enable them and apply the whole environment. The SQLite files remain on each machine.

## [04]-[PROBES_AND_ALERTS]

Run a probe where it can reach the endpoint. Evaluate its history in another terminal with the same cadence, namespace, environment, name and location.

```sh
zirbana telemetry probe https://shop.example.com --watch \
    --namespace shop --environment production --name storefront --location office
zirbana telemetry slo pages --namespace shop --environment production --name storefront --location office \
    --target 0.999 --window 30d --alert page=0.02:5m:1h --webhook https://alerts.example.com/zirbana
```

`telemetry probe` runs once. With `--watch` it repeats at `--every`, one minute by default. The timeout defaults to that interval. HTTP and HTTPS issue a GET without following redirects and expect 200 through 226. Use `--expect-from` and `--expect-to` to change that range. `tcp://` opens a connection to a specified port. `tls://` also verifies the handshake and records certificate expiry when available. `grpc://` and `grpcs://` ask the gRPC health protocol about the service in the path, or about the whole server without one.

`telemetry slo` uses seven days unless `--window` sets another duration. Any failure in an interval counts once against availability. An interval without a probe is unobserved. The result stays undetermined while those intervals could change it. Here `page` fires when one hour spends more than 2% of the 30-day error budget and the last five minutes exceed the equivalent rate. A single failed minute in the last five meets both conditions.

### [04.1]-[LIMITS_ON_METRICS]

```ts
export const production = environment(
    'production',
    host,
    alert('load=above:4:10m:3m', 'system.cpu.load_average.1m'),
    alert('sampled=absent:15m', 'system.uptime'),
);
```

```sh
zirbana telemetry alert production --webhook https://alerts.example.com/zirbana
```

Consecutive readings above four must span ten minutes for the first rule, with the latest at most 3 minutes old. `below` reverses the comparison. A stale value leaves the result undetermined. The second rule fires after 15 minutes without a reading from a previously observed series. `service` filters series and `rate` compares a counter's change per second.

`telemetry alert` judges the environment's declared rules against the caller's history. Run it after `metrics --retain`. Series labels identify alerts across releases, excluding container ID, deployment ID and service version. Use `--end host.name=web-2` to end alerts for a removed machine. Readings still in the window can recreate them.

### [04.2]-[DELIVERY]

Live `telemetry alert` evaluations record observed series and alert occurrences in the selected history even without a receiver. This lets an `absent` rule recognize a series that stops reporting. The command uses declared receivers unless `--webhook` overrides them.

`telemetry slo` records alert transitions and sends notifications only with `--webhook`. Without it, the command only reports results. On either command, `--until` reads historical data without changing alert state, ending subjects or sending pending notifications.

Manual webhook delivery sends a JSON `POST` with `delivery`, `occurrence`, `severity`, `alert`, `firing`, `since`, `through` and `evidence`. HTTP 2xx accepts a notification. Temporary failures leave work for the next live evaluation. Retries keep the same `Idempotency-Key`.

Firing alerts can accompany a successful command. A delivery error can produce a failing exit status. Use a distinct objective name per webhook and supply the full rule set on each live evaluation. Removing a rule closes its firing alerts. Retire an objective by evaluating once with its webhook and no rules.

### [04.3]-[CONTINUOUS_EVALUATION]

```ts
export const production = environment(
    'production',
    host,
    monitoring({ heartbeat: { endpoint: 'https://uptime.example.com/shop', every: '5m' } }),
    objective('storefront', probe('https://shop.example.com', '1m'), 0.999, '30d', {
        alerts: [{ name: 'page', budget: 0.02, short: '5m', long: '1h' }],
    }),
    objective('checkout', requests(shop.processes.web, { within: '300ms' }), 0.99, '30d'),
    alertReceiver('ops', alertSlack('SLACK_URL')),
);
```

With shared stores, the first of them that answers evaluates the combined history, probes and delivers alerts. The others follow what it knows and take over within seconds of its loss, with open alerts, silences, acknowledgements and the budgets of objectives:
- Stores that start or restart together find each other first, as one is lost only after ten seconds without an answer
- Stores that cannot reach each other all evaluate, as a repeated alert is better than a missing one
- Once such stores meet again, the older alert is told and the younger one stays quiet, unless its receiver accepted that one before
- Alerts that wait for their receiver when a store is lost go out from the next one, and arrive twice if they were sent in its last seconds
- After an outage or a split of the network, stores first take in what the others hold, for a minute at most, then take their turn
- Alerts that a store hears of from another one wait there for a minute per place in the order, so that the one that found them can tell first
- That minute counts from the end of a silence, the next attempt or the time a receiver asked for
- Without a shared store, each machine evaluates its own history, and the first one in name order hears the controllers

Public routes are probed from `monitoring.probeFrom`, else by the first store in service that is no entrance. If all stores are entrances, the first other machine in name order probes. Once the latest sample of a chosen machine is too old for the default metric rules below, the stores probe in its place. A store that has just started waits as long to hear of that machine. Wildcard hostnames are left out, as they name no host to connect to. Probes accept HTTP 200 through 451, so a 404 can show reachability. A process with [`api: grpc(...)`](definition.md#062-described_processes) whose route has no path is asked through the gRPC health protocol, as for its readiness. Machines without a store only probe. The store that evaluates gets their results through its history and tells of them, so it can also end the alert of a machine that is lost.

Count probes or requests in an `objective`:
- `probe(url, every)` uses the stricter probe defaults above. Its burn-rate rules are evaluated after each check, on `on` or where routes are probed
- `requests(program, { within })` counts what visitors sent over the routes of a process or container, as the proxy saw it
- Answers with status 500 or above are bad, and so are slower ones than `within`. Above, 99% of all requests have to succeed within 300 ms

Requests are counted per collection period, and each period becomes one record of the monitor. A window of 30 days so needs no telemetry of 30 days. The newest whole period stays out until the next one, as readings of other entrances can still arrive. A period nobody read counts as an average one of unknown outcome, one without requests not at all. Without a shared store, each entrance judges the requests it served itself.

Default metric rules accept samples up to 3 collection periods old, or with a period below 20 seconds, up to 2 periods and 20 seconds. In that time a machine can deliver a sample to a store although one request failed. Disable a default with `monitoring.disabled` or replace it with an `alert` of the same name.

| [INDEX] | [RULE]                 | [CONDITION]                                                                                               |
| :-----: | :--------------------- | :-------------------------------------------------------------------------------------------------------- |
|  [01]   | `disk-full`            | Writable filesystem above 90% of what programs without `root` can use, for one period                     |
|  [02]   | `restart-loop`         | More than 2 restarts of a program in five periods                                                         |
|  [03]   | `database-unreachable` | `postgres.up` reports a failed connection or stopped server                                               |
|  [04]   | `relay-stuck`          | Oldest pending outbox message older than five periods                                                     |
|  [05]   | `certificate-expiring` | Less than a sixth of the lifetime of a route certificate is left                                          |
|  [06]   | `route-unreachable`    | Public route probe fails                                                                                  |
|  [07]   | `machine-silent`       | Another machine sent no readings for five periods                                                         |
|  [08]   | `collection-late`      | Same silence, while a controller still reaches the machine over SSH                                       |
|  [09]   | `recovery-point-late`  | Changes past [`recoveryPointObjective`](backup-and-movement.md#021-continuous_archives) are in no archive |

Machines and scrape targets are unread unless their latest `collection.success` within this time is a success. Alerts about an unread one turn undetermined unless they fire. Alerts about the others can recover meanwhile. `absent` rules open nothing for an unread machine, as `machine-silent` reports it.

`machine-silent` and `collection-late` need a shared store, as each monitor otherwise reads its own machine alone. The five periods begin anew when a monitor starts.

Machines that were switched off with [`machine drain --off`](machines.md#041-drain) are neither silent nor late. The leader names them to the stores, so no alert opens, the heartbeat does not wait for them, and the stores probe in their place at once. A machine that starts again counts as switched off until it answers, for 10 minutes at most. Then the five periods begin anew.

### [04.4]-[HEARTBEATS]

`monitoring.heartbeat.every` sets the interval between POST requests to the external service. Have the service report missed pings. Monitors on separate machines need a shared store to combine their reports. Controller leaders report to every monitor with a store over SSH.

Whichever monitor evaluates also pings. It first needs a fresh `monitoring.success` value of 1 for each `monitoring.worker` below. Only the latest value counts, and after a restart its own evaluation must have succeeded anew. Unread sources make an evaluation unhealthy, except machines that `machine-silent` or `collection-late` reports.

Pings continue while alerts fire. They stop once an alert has waited for longer than `every` and no receiver accepted it, as when a key was revoked, since no alert could report that. Acknowledged alerts do not count, and silenced ones begin to wait when the silence ends. `alert list` shows why the receivers refused.

- `evaluation` and `routes` must be reported within 2 collection periods
- Each `objectives/<name>` must be reported within twice its interval plus its timeout
- Once a leader of the current enrollment is known, `controller:<session>` must be reported by the leader within one lease period
- What a machine without a store or a single other store probes gets one collection period more than the age up to which samples count, at least
- Objectives with `on` are not needed once that machine is reported as silent

Monitors learn who leads from each report of the leader, from the installation of the first controller before it starts, and from each `apply`. An installation goes on when a monitor does not answer, as the leader tells it later. When a first installation fails or is interrupted, pings can wait for a leader that never came. Repeat the command, or run `controller remove` for that machine.

`controller remove` tells all monitors when the last controller leaves. One that does not answer goes on waiting for a leader, so its pings stop. The command names it and ends as failed. Repeat the removal once it answers, even if `controller status` no longer lists the machine, or run `apply`. Before each ping, the monitor reads the current requirement and skips the ping when that read fails.

When [moving deployment state](definition.md#05-stores) with controller records, `state move` updates the monitor from the destination. SSH failures can leave the environment in `remaining` after its records moved. Restore access to the monitor and repeat the move with the original definition. Rehearsal records move with state. Telemetry and alert history stay on their machines.

Controllers from the previous store do not count toward the heartbeat. Until you [reinstall](releases.md#041-controllers) at the new shared store, pings can resume without a leader. Installing the first controller there starts a new enrollment and requires fresh health reports. Local state does not support controllers.

Controller leaders schedule queue, backup and drift reviews once per leadership lease. With the default one-minute lease, the leader reports health every ten seconds. A [duty](releases.md#041-controllers) that has failed for a whole lease stops the heartbeat until it succeeds. One that waits behind a deployment or for its first turn does not.

Without the [retained release inputs](releases.md#041-controllers), the leader can dispatch a new deployment but cannot refresh its health report.

### [04.5]-[CONTROLLER_ALERTS]

Controller leaders send `drift`, `backup-late`, `rehearsal-late` and `dead-job` observations to the first shared store that answers. Drift review runs before automatic repair and can wait behind deployment or [machine upkeep](machines.md#031-upkeep). Repair does not depend on it: if the review fails or the monitor cannot receive it, the leader logs that and still repairs. Repair proceeds only while the whole-environment release under review remains current.

When a duty of the leader fails for a whole lease, the monitor opens `duty-failing` for it, with the last reason. One success ends it.

While copies of a [range](machines.md#061-scaling) have no machine for longer than a heartbeat, the monitor opens `demand-unmet` for their process. The alert has the wanted and the placed count and what is in the way. It opens for a pool as well when its `spend` does not pay for its `min`. It ends once every copy has a place or fewer suffice.

When an enrolled controller does not report for a whole lease while its machine is in service, `controller-silent` opens for that machine. It stays closed while no location reaches the machine itself, as `machine-silent` and the [recovery](machines.md#07-loss) attend to that. The next report ends it.

Partial reports can open drift alerts for known differences and still allow repair. While the default `drift` rule is enabled, unread resources prevent the leader from reporting a successful review. Omitting a subject from a partial report leaves its existing drift alert open.

Controllers track each source from the first scheduled start at or after enrollment. Once a run's `within` expires, a missing scheduled copy can trigger `backup-late` even when the next run already produced a fresh copy. The alert names the missed start. A later complete review with a newer copy clears it. On-demand copies do not count.

If the listing is incomplete, the controller waits for a complete reading before judging the affected source. The controller skips intervals that pruning could have emptied. Changing the schedule starts a new review period. Deployment state carries the last review that a monitor accepted, so a missed run is reported again until one has it.

Set `rehearsals` of `backup` to restore the newest available archive into a disposable instance on the first machine that evaluates alerts, or on `rehearsals.on`. With [`continuous`](backup-and-movement.md#021-continuous_archives), each PostgreSQL server is also replayed to its newest instant, and `rehearsal-late` names the server where that no longer works. A long rehearsal holds up no review of backups. The attempt interval `every` also sets the default time limit `within`. Deployment state records the archive, attempt and last successful restore separately, with the time that restore took. `freshFor` measures age since the last success or, before the first success, since enrollment. A failed attempt leaves that timestamp intact.

Each controller, leader or not, also probes the other machines over SSH and each public hostname at the recorded addresses of each other entrance, once per heartbeat. For a wildcard, it asks for a name below it. It leaves out hostnames behind an edge and entrances that are taken out of service, except those taken out because they did not serve. A probe has a third of a lease and runs beside the others. Any answer counts, also a refused login. A machine is silent when no controller that reaches something else has reached it for a lease, by the clock of the store. Behind a jump host that does not answer, it is unknown. While a lost machine waits for you, `machine-silent` shows the reason.

Controllers track each [dead letter](jobs-and-streams.md#04-retries_and_dead_letters) by database, queue, job and finish time. Once a receiver accepts its firing notification, the controller releases that occurrence for ordinary expiry. An operator can use `queue release` explicitly. Acknowledging or silencing an alert leaves an undelivered job retained.

### [04.6]-[RECEIVERS]

Declare an `alertReceiver` with a stable name and transport. Its `minimum` defaults to `info`, followed by `warning`, `error` and `critical`. Metric and burn-rate rules default to `warning`. Set `timeout` to limit each delivery attempt. Webhook headers, the Slack URL, PagerDuty routing key and SMTP relay URL come from named application secrets. The last declaration for a name wins.

| [INDEX] | [RECEIVER]       | [ACCEPTANCE]                           |
| :-----: | :--------------- | :------------------------------------- |
|  [01]   | `alertWebhook`   | HTTP 2xx                               |
|  [02]   | `alertSlack`     | HTTP 200 with `ok`                     |
|  [03]   | `alertPagerDuty` | HTTP 202 with success and matching key |
|  [04]   | `alertMail`      | SMTP relay acceptance                  |

Occurrences span one firing interval for a rule and subject. A newly eligible receiver can receive the firing notification on the next live evaluation if the alert still fires. Recovery follows the original receiver and endpoint. Removing a receiver or changing its endpoint can leave deliveries pending for the original destination.

PagerDuty uses the occurrence ID as its deduplication key for trigger and resolve events. When a trigger exceeds 512,000 bytes, `custom_details` has the beginning of the alert as text, in `excerpt`. The monitor retains the evidence.

Temporary failures retry with the same delivery ID, after a second at first and after five minutes at most. If a receiver sends `Retry-After`, no store sends it an alert before that time. A lost response can cause duplicates.

Redirects, HTTP 4xx responses other than 408, 409, 425 and 429, and permanent SMTP failures are refusals. The monitor offers a refused notification again every 15 minutes while the alert fires, and after the alert ended if no receiver accepted it. An alert therefore arrives once the receiver works again.

Slack gets each notification as one message of up to 150,000 characters. For longer evidence, its last line says how much more the monitor has. The monitor waits a second after each message, as Slack takes no more.

After a lost reply or interruption, a retry sends the notification again. Webhooks, PagerDuty and mail get a key by which they can recognize the repeat, and Slack may show it twice. `zirbana alert list production` says of such a delivery that it may have arrived. In `--json` output, `"inDoubt": true` means the same. Confirmation clears the doubt. Refusal on retry leaves the earlier outcome unknown.

When an alert ends, the monitor sends recovery to each receiver that took the firing notification or may have. For example, if Slack never replied to the first attempt and refused the retry, the monitor still sends recovery.

After sending a notification to Slack again, the deployed monitor logs a warning with the receiver, delivery ID and occurrence ID. For a manual evaluation, use `telemetry alert production --progress text` to see the warning on standard error.

### [04.7]-[INCIDENTS]

```sh
zirbana alert list production --active
zirbana alert acknowledge production <occurrence>
zirbana alert silence production --for 30m --rule restart-loop --subject host.name=web
```

These commands reach deployed monitors over SSH. Each machine keeps probe results, occurrences, silences and deliveries beside its observations. They survive restart. Commands and controllers go by the monitors that run. After an `apply` that failed to move monitoring, that is still the former one. Without `--machine`, the commands ask the first shared store that answers, and the others learn of a silence or an acknowledgement within seconds. Without a shared store they ask every machine. Manual evaluations use the caller's history.

`alert list` shows active silences, up to 100 occurrences per machine by default and the evidence for each occurrence. Drift alerts show recorded, observed and declared values. Omit `--active` to include alerts that recovered after repair. Use `--since` and `--limit` to narrow the list. Use `--machine` to read one host, including a former monitor still in the environment. A partial response names unread machines.

For each receiver, the report lists firing and recovery deliveries separately as accepted, pending, sending, throttled or refused, or as withheld with the reason: acknowledged, ended in a silence, ended after its refusal, or a repeat of the occurrence it names. With `--json`, `recipients` of an alert has an entry for each, with the name in `receiver`, the delivery of the `firing` and that of the `recovery` once there is one. Each delivery has its `state`, its `attempts`, the receipt or failure of the last one in `outcome`, the reason in `withheld`, and in `at` the time of the next attempt while it is pending, throttled or refused. A pending delivery can wait past that time for an earlier notification, a silence or the receiver's rate limit.

Acknowledgement suppresses further firing notifications for that occurrence. A silence delays matching notifications while evaluation continues. If the alert recovers during the silence, receivers that saw or may have seen the firing still get recovery. Set `monitoring.keep` to change the default 90 days of recovered occurrences. Pending deliveries can keep them longer.

## [05]-[COST]

`zirbana cost production` lists catalog quotes for machines, disks, snapshots, images, reserved addresses, shared filesystems of a supplier and hosted PostgreSQL instances, available quotas and reservations, and resources without quotes. Resources declared as existing stand in the report without a price. A line groups identical machines at the price of one. Snapshots and images show the rate of their supplier per gigabyte, as their size is unknown until they exist. The report adds up what all of them cost per hour however much they are used, one total for each currency, and names what costs by use beside that, such as the files stored on Amazon EFS. Members of a [machine pool](machines.md) count once they are ordered. Hostinger is paid ahead, so its rate is the renewal amount over the hours of the term. DigitalOcean caps a month, which the line of a server shows.

```sh
zirbana cost production --billed-from 2026-11-01 --billed-until 2026-12-01
```

Dates request the bill of each account that holds a machine, disk, shared filesystem, gateway, hosted database or bucket of the environment, or a server in `retireMachines`. The end date is excluded. The statement covers the whole account, subscription or project and names the resources it was asked for. Resources without a bill to read are listed as such: servers reached over SSH or Incus, databases at Neon, and buckets at Cloudflare R2 and DigitalOcean Spaces.

`cost` ends with status 69 when a quote, a price list or a bill could not be read, as asking again may help. It still prints the rest. The report names everything else that is missing, and the status stays 0:
- Resources that cost by use, such as a snapshot whose size nobody knows, and those whose price is unknown
- Resources without a bill to read, and Google Cloud projects without an entry in `billingExports`
- Support, commitments and other charges that a Google Cloud billing account pays for no project
- Resources behind the charges at AWS, when it reports them by region alone. The amounts are whole

Set `billingExports` by Google Cloud project ID to read charges from BigQuery. BigQuery bills by scan and AWS Cost Explorer by page. DigitalOcean returns estimates. Hostinger returns subscription prices and renewal dates, and no charges. [Charges and credentials by provider](../../crates/cloud/costs/README.md#02-charges)

```ts
const production = environment('production', host, {
    billingExports: { shop: 'finance.billing.gcp_billing_export_v1_0A1B2C_3D4E5F_6A7B8C' },
});
```

## [06]-[NOT_BUILT]

- Take the traces, logs and metrics of a program on its own machine, which passes them on to all stores
- Signals taken there outlast the loss of any store, and another store then replaces no container
- Taking them there needs a listener for signals alone, and other addresses in clusters than on machines
- Until then, the exporter of the app keeps what it can while its store is away
- Publish a public status view that exposes route availability with no internal evidence
