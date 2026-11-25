# [OBSERVATION]

Facts behind observation as a category of this product: what every app process, part, machine, container, and act of the engine can report with no row, which pipeline and stores hold it on one small machine, what dashboards, alerts, uptime probes, and error tracking are derived from, how a person and an agent read it, and whether telemetry and an app's analytical store are one member. Specs were read at `HEAD` `18801d2` on 2026-11-24 through `git show`. Sources were read that day at the newest release of each project, in source at its tag where code decides a fact, and through vendor pages for prices; four research agents gathered them, with notes and shallow clones under `<scratchpad>/agents/observation/{sdk,parts,stores,hosted}/`. Trials ran that day on this Mac's Docker (Colima, Docker 29.5.2, Ubuntu 24.04 guest with kernel 6.8, 4 CPUs, 6 GiB), in containers named `zirbana-trial-observation-*` and removed after. Memory is read twice: `docker stats` working set (cgroup usage less inactive file cache) and the summed `VmRSS` of every process in the container's cgroup, the second including mapped binaries. Load is `telemetrygen` v0.166.0 sending 100 spans and 100 log records a second for 200 s into one Collector, which also scraped the guest's host metrics and Docker's container statistics every 10 s (751 series). Sections 02, 03, and 06 hold the one form the facts select, as the directing session asked; rows elsewhere record facts. A third round of 2026-11-24 settled `local`, the environment of a developer's own computer: its trials ran on the Docker context current that night, `colima`, served by a Lima 2.3.0 guest (Docker 29.5.2, Ubuntu 24.04.4, kernel 6.8, cgroups v2 under `cgroupfs`, 4 CPUs, 5.77 GiB), in containers named `zirbana-trial-obslocal-*` and removed after, and read memory a third way, as `anon` of each container's cgroup `memory.stat`, the part no page cache gives back, with `<scratchpad>/agents/observation-local/meter.sh` printing all three.

Citations take these forms:
- `FILE:line` cites a spec at `HEAD`, where `SHAPE`, `DESIGN`, `BRIEF`, `ARCH`, and `STANDARD` are the files of `docs`
- `<repo>@<tag>:<path>#L<n>` cites a file of a GitHub repository at a tag, and a bare URL cites a vendor page read on 2026-11-24
- `[Tn]` names a trial of the first round, `[Rn]` one of the second, and `[Ln]` one of the third, all in section 04.3, and `[Un]` one still owed, in section 09

## [01]-[TOPIC]

A company built from nothing learns that something broke from a customer unless every app, part, machine, and change reports to one place that keeps it, draws it, and wakes a person: all ten companies of `research/coverage.md` section 02 meet logs, metrics, dashboards with alerts, uptime checks, and error tracking in their first year, and seven of them traces and a collector. Today each of those is a file a team writes (Collector YAML, dashboard JSON, alert rules, a probe list, an SDK key per app), 39 files in the OpenTelemetry demo alone (`coverage.md` section 03). In this product observation is a category an environment holds, as backup is: every environment gets it with no row, every app and part reports into it because the engine writes both ends of each join, dashboards and alert rules are derived from what the definition already states, and a grown company moves it to a vendor with one environment value.

## [02]-[CONSUMER_WRITES]

The company with no money writes nothing for observation. Its whole definition, one machine and two apps, holds no telemetry line:

```typescript
// backend.ts
import { backend, environment, machine } from 'zirbana';
import { backblaze } from 'zirbana/backblaze';
import { cloudflare } from 'zirbana/cloudflare';
import { doppler } from 'zirbana/doppler';
import { github } from 'zirbana/github';
import { hetzner } from 'zirbana/hetzner';
import { api } from './apps/api/app.ts';
import { storefront } from './apps/storefront/app.ts';

const web = machine('web', hetzner.server({ size: 'cx23', region: 'fsn1' }));
const zone = cloudflare.zone('<domain>');

export default backend('shop', {
    account: { repository: github.repository(), zones: [zone], secrets: doppler.project('shop'), store: backblaze.b2('<bucket>') },
    apps: [storefront, api],
    environments: [environment('production', { machines: [web] })],
});
```

The same company at fifty people, with a machine of its own for telemetry, a pager, a mail address, and later a vendor's hosted form:

```typescript
// backend.ts, production grown
const watch = machine('watch', hetzner.server({ size: 'cx33', region: 'fsn1' }));

environment('production', {
    machines: [web, box, watch],
    on: web,
    instances: [instance(telemetry, 'main', { on: watch, retention: '90d' })],
    alerts: [pagerduty.service('<service>'), mail('oncall@<domain>')],
});

// the same environment on a vendor's form, replacing the instance row
environment('production', {
    machines: [web, box],
    on: web,
    forms: [grafana.cloud({ stack: '<stack>' })],
    alerts: [pagerduty.service('<service>')],
});
```

An app that wants an alert on a metric its own code emits states it in its own row, in names of OpenTelemetry instruments and never in a store's query language:

```typescript
// apps/ledger/app.ts
export const ledger = app('ledger', node('./apps/ledger'), {
    needs: { db: postgres() },
    processes: { web: { entry: 'dist/server.js', port: 3000 } },
    alerts: [above('ledger.unsettled', 0, { for: '30m' })],
});
```

What differs between the two companies:
- Rows added are environment rows alone: `instances` to place the stores on a machine of their own, `alerts` to name destinations, and `forms` to take a vendor's form
- No app row, app code, or test changes between them: every process keeps the same `OTEL_*` variables pointing at its own machine's Collector, and only the Collector's exporter changes
- `telemetry` is an import of the declaring package passed uncalled to `instance`, as `postgres` is (`SHAPE:150`), since the category has no request under `needs`
- `retention` of the telemetry instance is the one value a company tunes, 30 days where unstated
- `alerts` of an app is optional, and every routed process already has derived alerts with no row
- With no `alerts` row an environment's alerts open and close issues in the definition's own repository, assigned to its people, which GitHub mails to each assignee and watcher and pushes to an assignee's phone

On `local` the definition holds no telemetry line either, and a developer reads a log line, a trace, and a metric of their own app with commands they already type:

```bash
zirbana up                          # parts, the Collector, and three stores start; Grafana does not
zirbana exec api -- npm run dev     # each output line prints here as before and enters the log store
zirbana logs api --follow           # the same lines from the store, every process of `api` merged
zirbana connect telemetry           # starts Grafana, opens http://127.0.0.1:<port> at the `api` dashboard, its traces, its metrics
```

When the same backend runs on a machine:
- `backend.ts` gains the machine and environment rows that growth already adds, and holds no telemetry line in either
- `apps/api/app.ts`, the app's code, its tests, and its `alerts` rows stay as they are
- `logs` and `connect telemetry` read the same names, the same dashboards, and the same rules, naming that environment
- `OTEL_*` values differ, and the engine writes them in both places

## [03]-[ENGINE]

From those lines the engine runs, in every environment with machines, one Collector on each machine, one telemetry instance (three stores and Grafana) on the environment's `on` machine or where an `instance` row places it, and nothing more; `local` holds the same members at the grain of a session, section 03.1. Each join between two services that must agree is written from one statement:

| [INDEX] | [JOIN]                            | [STATED_BY]                      | [ENGINE_WRITES]                                                                                                                                                                                                       |
| :-----: | :-------------------------------- | :------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Collector and every app exporter  | Nothing                          | `OTEL_EXPORTER_OTLP_ENDPOINT` at its machine's Collector on port 4318, `OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf`, `OTEL_LOGS_EXPORTER=none`, in every process container and under `exec`                            |
|  [02]   | One process across three signals  | The app's and process's names    | `OTEL_SERVICE_NAME=<app>` and `OTEL_RESOURCE_ATTRIBUTES` with backend, environment, process, and revision, and the same keys from container labels on its logs                                                        |
|  [03]   | Container output and the pipeline | Nothing                          | Docker's `json-file` driver with `max-size`, `max-file`, `tag`, and `labels`, read by `file_log`'s `container` operator with offsets kept in `file_storage`; the one log path of every process and part               |
|  [04]   | Zero-code instrumentation         | The app's base                   | The OpenTelemetry Operator's layer for `node`, `python`, and `dotnet` copied into the image, with its variables, unless the lockfile already names an SDK                                                             |
|  [05]   | Each part and its receiver        | The part's member                | A monitoring role (`pg_monitor`) on PostgreSQL, an `info`-only ACL user on Valkey, `-metricsPort` on SeaweedFS, Traefik's OTLP metrics and traces                                                                     |
|  [06]   | Machine and daemons               | The machine row and daemon rows  | `host_metrics` over the host's root, `docker_stats`, the journal, and the engine's `logs/<name>.log` files of decision [236]                                                                                          |
|  [07]   | Collector and store               | `hosting`, `forms`, `instances`  | One `otlp_http` exporter with a path per signal to the three stores, metric names in one Prometheus form every store is set to, or the vendor's endpoint with its credential read from the secret store               |
|  [08]   | Store and Grafana                 | Nothing                          | Provisioned datasources: Prometheus type over VictoriaMetrics, the VictoriaLogs plugin, Jaeger over VictoriaTraces                                                                                                    |
|  [09]   | Definition and dashboards         | Apps, processes, routes, parts   | One dashboard per environment, app, part member, and machine, written as provisioned files                                                                                                                            |
|  [10]   | Definition and alert rules        | The same, and `alerts` of an app | Rules per route, worker, part, machine, and certificate, and each app's own `above` and `below` rows                                                                                                                  |
|  [11]   | Alert and destination             | `alerts` of the environment      | With no row, a `workflow_dispatch` of the generated workflow, which turns each alert into an issue assigned to the account's people; with rows, Grafana contact points                                                |
|  [12]   | Route and probe                   | Each route                       | An `http_check` target on every machine's Collector, and an outside probe at the account's DNS vendor or code host                                                                                                    |
|  [13]   | Exception and error view          | Nothing                          | The `exceptions` connector turning each recorded exception into a log record and a counter by service and `exception.type`, with an alert per new type that opens its own issue                                       |
|  [14]   | Engine's acts and the timeline    | Each `plan`, `apply`, release    | Spans of each act and one log record per act, exported through the same forward the act opened, shown as annotations on every dashboard                                                                               |
|  [15]   | Retention and the machine's disk  | `retention`, the machine's plan  | Each store's own bound: time and a free-space floor on VictoriaMetrics, a share of the disk on VictoriaLogs and VictoriaTraces, `max-size` and `max-file` on every container's log, a memory limit on every container |

Under `scheduling: 'cluster'` the Collector is a DaemonSet that reads `/var/log/pods` through the same `file_log` `container` operator as join [03], and join [01] takes the node's address from the downward API; no row changes. The three stores and Grafana sit on a Docker network of their own that only the Collector and Grafana join, so an app reaches the Collector's receivers and nothing of the stores. Under a hosted form joins [07] to [10] address the vendor and the self-hosted instance is removed, and joins [01] to [06] stay, since the Collector on each machine still reads its host, its containers, and its parts.

### [03.1]-[LOCAL]

`local` runs apps through `exec` on this computer with no image (`SHAPE:405`, `DESIGN:941`), its parts as development parts in the engine's guest, started by `up` or `exec` and removed at session end with their volumes kept (`DESIGN:1034` row [06]), and holds no machine row. Telemetry there is the same members with the same provisioned datasources, dashboards, and rules, each difference derived from what `local` is and none stated by a row:

| [INDEX] | [THING]           | [ON_A_MACHINE]                           | [ON_LOCAL]                                                                         | [DERIVED_FROM]                   |
| :-----: | :---------------- | :--------------------------------------- | :--------------------------------------------------------------------------------- | :------------------------------- |
|  [01]   | Collector, stores | Stable instance                          | Development parts of the session, started beside the parts in parallel             | Lifetime of every part of local  |
|  [02]   | Grafana           | Stable, evaluating rules                 | `expiring('1h', { renew: 'activity' })` from `connect telemetry` or an MCP read    | Nobody reads it unasked          |
|  [03]   | Grafana's image   | Pulled at `apply`                        | Pulled at its first start, the VictoriaLogs plugin baked in                        | Unpacking fills guest page cache |
|  [04]   | Receivers         | Every one of section 04.2                | `otlp`, `file_log`, `docker_stats`, and the parts' own                             | No machine row, no zoned route   |
|  [05]   | Bounds            | `retention` 30 days, a share of the disk | 7 days, 1 GiB on VictoriaLogs and VictoriaTraces, a memory limit per container     | A laptop's disk and guest memory |
|  [06]   | Alerts            | Issues, or `alerts` destinations         | vmalert evaluates every rule, notifying nobody; Grafana and the MCP read its state | No issue opens from a laptop     |
|  [07]   | Machine dashboard | One per machine                          | None                                                                               | No machine row                   |

Three joins of section 03 take another form on `local`, each from where an `exec` process runs:
- Join [01]: `OTEL_EXPORTER_OTLP_ENDPOINT` is `http://127.0.0.1:<port>`, a free port the engine picks and publishes from the Collector, which the guest forwards to this computer; a Node and a Python process on macOS reached the guest's Collector that way [L6]
- Join [03]: `exec` holds the process's standard output and error as two pipes, leaves its input on the terminal, writes each line to its own output or error unchanged, and exports it as one log record with the process's resource attributes and its stream, as `json-file` keeps it on a machine, through the `logs` feature of `opentelemetry` 0.33.1 (ledger row [49], `research/crates.md:767`) over `opentelemetry-otlp` 0.33.1; `OTEL_LOGS_EXPORTER=none` holds on `local` too, and output stays the one log path, since the guest mounts nothing of this computer (`DESIGN:508`) and a file there reaches no Collector
- Join [04]: with no image, `exec` sets the variables the image's base sets and points them at layers kept in the engine's folder: Node's Linux layer is plain JavaScript and ran on macOS unchanged, `OTEL_NODE_RESOURCE_DETECTORS=env,host,os,process` keeping it from probing a cloud's metadata address, Python's is resolved per app (section 05.1), and .NET takes `opentelemetry-dotnet-instrumentation-macos.zip` of the same release [L6]

A container of `local` (a part, or an app that `apply` of `local` runs) takes `json-file` read by `file_log` as on a machine, and each backend's Collector keeps only records of containers labelled with its backend through a `filter` processor, since two backends' sessions share the guest and neither `file_log` nor `docker_stats` v0.166.0 selects containers by label (`receiver/dockerstatsreceiver/config.go#L31-L45` holds `excluded_images` alone).

Pipes keep the stream and end lines in LF, and no keystroke enters a record, where a pseudo-terminal merged output and error, ended lines in CRLF, and echoed typed input into the log (second round); a program that checks its output for a terminal drops its colors and progress bars under `exec`, as it does in a container on a machine.

What the forms cost on this guest in MiB of working set, `anon`, and `VmRSS`, idle after 90 s where a row names no load, vmalert's 3 MiB idle [T6] left out:

| [INDEX] | [FORM]                                                      | [WORKING_SET] | [ANON] | [VMRSS] | [TRIAL] |
| :-----: | :---------------------------------------------------------- | :-----------: | :----: | :-----: | :-----: |
|  [01]   | Present draft: contrib Collector, three stores, Grafana     |      357      |  340   |   780   |  [L1]   |
|  [02]   | Session form, contrib Collector, Grafana not started        |      140      |  132   |   337   |  [L2]   |
|  [03]   | Session form, Collector built by `ocb`, after 2 minutes     |      97       |   90   |   206   |  [L4]   |
|  [04]   | The same after 60 minutes of the dev load                   |      140      |  131   |   248   |  [L9]   |
|  [05]   | Grafana while a developer reads                             |      198      |  187   |   423   |  [L1]   |
|  [06]   | Aspire dashboard 13.6.5 idle, then after 10 minutes of load |   60 to 90    | 58, 87 | 131,163 |  [L8]   |

- Start: the four containers of the session form answered their health checks 0.39 s after four parallel `docker run` calls with images present, and Grafana answered 2.77 s after `docker start` on an empty volume and 0.94 s on its kept one [L5]
- First `up` downloads 42 MB for the `ocb` Collector gzipped and 41 MB for the three stores; Grafana's 467 MB compressed (1.89 GiB on disk, its VictoriaLogs plugin's every-platform release unpacking to 332 MB of it) waits for the first `connect telemetry` [L5]
- Disk after an hour of the dev load: 4.9 MB over the four volumes (VictoriaTraces 3.4, VictoriaMetrics 1.0, VictoriaLogs 0.27, the Collector's offsets 0.13), for 36,002 log records, about 108,000 spans, and 637 series; `telemetrygen`'s repeated records compress far better than an app's own [L9]
- A developer who never opens a dashboard pays 140 MiB of working set in the guest after an hour, and one who opens one pays about 200 MiB more while it runs; the Mac pays what the guest touched, up to the guest's half of its memory (`DESIGN:508`), since a 600 MiB file in a guest's tmpfs left both VM processes' RSS within 60 MiB of where it was once removed (second round), so Grafana's 1.89 GiB unpacked into page cache costs the Mac memory too, and pulling it only when asked is what spares that

Forms refused for `local`, each with the fact:
- The present draft unchanged: five containers and 357 MiB of working set on every `up`, Grafana over half of it for a person who may never open it [L1]
- No telemetry on `local`: `zirbana logs` would read another source, the zero-code layers would never run under `exec`, and a developer would first meet traces, derived dashboards, and an `above` row of their app in production
- A field or flag that turns it on: a second paradigm the owner refused, and the cost it would save is the session form's memory measured
- One in-memory viewer (Aspire dashboard 13.6.5, otel-desktop-viewer v0.8.0, otel-tui v0.7.6): Aspire held 60 to 90 MiB against the session form's 97 to 140 [L8] and keeps up to 100,000 logs and traces in memory (`dotnet/aspire@v13.6.5:src/Aspire.Dashboard/Configuration/DashboardOptions.cs#L322-L330`), but none reads PromQL, LogsQL, or Grafana's provisioned files, so every derived dashboard and rule would take a second renderer and differ from production
- Mail's precedent, Mailpit under `local` (`research/integrations.md` section 04.2), rests on `local` sending no real mail; telemetry has no such reason, and the same stores serve

## [04]-[MEMBERS]

### [04.1]-[RELEASES]

Newest release of each project read for this topic, from one GitHub GraphQL batch on 2026-11-24 and each project's release page:

| [INDEX] | [PROJECT]                          | [RELEASE]                                  | [DATE]     | [LICENSE]             |
| :-----: | :--------------------------------- | :----------------------------------------- | :--------- | :-------------------- |
|  [01]   | OpenTelemetry Collector core       | v0.166.0, `ocb` `cmd/builder/v0.166.0`     | 2026-11-24 | Apache-2.0            |
|  [02]   | Collector contrib and releases     | v0.166.0, newest image on GHCR 0.165.0     | 2026-11-24 | Apache-2.0            |
|  [03]   | Grafana Alloy                      | v1.22.0, Collector v0.164.0 inside         | 2026-11-13 | Apache-2.0            |
|  [04]   | Vector                             | v0.62.0                                    | 2026-11-16 | MPL-2.0               |
|  [05]   | VictoriaMetrics single-node        | v1.157.0                                   | 2026-11-23 | Apache-2.0            |
|  [06]   | VictoriaLogs                       | v1.54.0                                    | 2026-11-13 | Apache-2.0            |
|  [07]   | VictoriaTraces                     | v0.13.0                                    | 2026-11-05 | Apache-2.0            |
|  [08]   | ClickHouse                         | v26.11.1.2942-stable                       | 2026-11-24 | Apache-2.0            |
|  [09]   | ClickStack (was HyperDX)           | `@hyperdx/app` 2.47.0                      | 2026-11-23 | MIT                   |
|  [10]   | SigNoz                             | v0.151.0, installed through Foundry v0.5.0 | 2026-11-18 | MIT outside `ee/`     |
|  [11]   | Grafana                            | v13.3.2                                    | 2026-11-24 | AGPL-3.0              |
|  [12]   | Loki                               | v3.7.10, v4.0.0-rc.4 of 2026-11-20 `pre`   | 2026-11-13 | AGPL-3.0              |
|  [13]   | Tempo                              | v3.1.1                                     | 2026-10-21 | AGPL-3.0              |
|  [14]   | Mimir                              | 3.2.6                                      | 2026-11-18 | AGPL-3.0              |
|  [15]   | Pyroscope                          | v2.4.4                                     | 2026-11-20 | AGPL-3.0              |
|  [16]   | `grafana/otel-lgtm`                | v0.41.1                                    | 2026-11-20 | Apache-2.0            |
|  [17]   | OpenObserve                        | v1.2.0                                     | 2026-11-24 | AGPL-3.0              |
|  [18]   | Quickwit                           | v0.9.3                                     | 2026-10-22 | Apache-2.0            |
|  [19]   | GreptimeDB                         | v1.3.1, v1.4.0 nightly of 2026-11-23       | 2026-11-13 | Apache-2.0            |
|  [20]   | Parseable                          | v3.2.7                                     | 2026-11-17 | AGPL-3.0              |
|  [21]   | Perses                             | v0.55.1                                    | 2026-11-02 | Apache-2.0            |
|  [22]   | Alertmanager                       | v0.35.1                                    | 2026-11-24 | Apache-2.0            |
|  [23]   | Gatus                              | v5.38.0                                    | 2026-10-28 | Apache-2.0            |
|  [24]   | Uptime Kuma                        | 2.5.12, 3.0.0-beta.2 of 2026-11-22 `pre`   | 2026-11-17 | MIT                   |
|  [25]   | Sentry self-hosted                 | 26.11.0                                    | 2026-11-18 | FSL-1.1-Apache-2.0    |
|  [26]   | GlitchTip                          | v7.0.0, on GitLab                          | 2026-11-09 | MIT                   |
|  [27]   | Bugsink                            | 2.6.3                                      | 2026-11-06 | PolyForm-Shield-1.0.0 |
|  [28]   | OpenTelemetry eBPF Instrumentation | v1.0.0, first stable                       | 2026-10-30 | Apache-2.0            |
|  [29]   | OpenTelemetry Operator             | v0.163.0                                   | 2026-11-11 | Apache-2.0            |
|  [30]   | Semantic conventions               | v1.45.0; specification v1.63.0             | 2026-11-02 | Apache-2.0            |
|  [31]   | ntfy                               | v2.38.2                                    | 2026-11-24 | Apache-2.0            |
|  [32]   | Collector `otlp` distribution      | 0.166.0, `-arm64` image on GHCR            | 2026-11-24 | Apache-2.0            |
|  [33]   | VictoriaLogs Grafana plugin        | v0.34.0                                    | 2026-11-06 | Apache-2.0            |
|  [34]   | Aspire                             | 17.0.0; dashboard image `latest` 13.6.5    | 2026-11-18 | MIT                   |
|  [35]   | otel-desktop-viewer                | v0.8.0                                     | 2026-11-21 | Apache-2.0            |
|  [36]   | otel-tui                           | v0.7.6                                     | 2026-11-21 | Apache-2.0            |
|  [37]   | Lima                               | v2.3.0                                     | 2026-11-06 | Apache-2.0            |
|  [38]   | `import-in-the-middle`             | 3.7.0, 3.6.0 in the Node layer             | 2026-11-24 | Apache-2.0            |

### [04.2]-[SOURCES_OF_SIGNALS]

What each thing of a backend exposes at its newest release, and the Collector component that reads it, stability from each component's `metadata.yaml` at contrib v0.166.0:

| [INDEX] | [THING]          | [EXPOSES]                                                                              | [READ_BY]                                             | [STABILITY]            |
| :-----: | :--------------- | :------------------------------------------------------------------------------------- | :---------------------------------------------------- | :--------------------- |
|  [01]   | App process, SDK | OTLP from the SDK, configured by `OTEL_*` alone                                        | `otlp` receiver                                       | Stable                 |
|  [02]   | PostgreSQL 19.0  | Statistics views and its log; no metrics endpoint in the 19 release notes              | `postgresql` receiver over SQL                        | Beta, tested 13 and 17 |
|  [03]   | PgBouncer 1.26.1 | `SHOW STATS`, `POOLS`, `SERVERS` on its admin console; no metrics endpoint             | `pgbouncer_exporter` v0.12.1 under `prometheus`       | Beta                   |
|  [04]   | Valkey 9.2.0     | `INFO`, `COMMANDLOG`, slowlog; `INFO` still prints `redis_version`                     | `redis` receiver                                      | Beta, tested Redis     |
|  [05]   | SeaweedFS 4.55   | Prometheus `/metrics` on `-metricsPort`, 0 (off) by default, on every role             | `prometheus` receiver                                 | Beta                   |
|  [06]   | Traefik v3.8.0   | OTLP metrics and traces (GA), OTLP logs and access logs behind `experimental.otlpLogs` | `otlp` receiver                                       | Stable                 |
|  [07]   | Machine          | `/proc`, `/sys`, file systems                                                          | `host_metrics` with `root_path`                       | Beta                   |
|  [08]   | Containers       | Docker's statistics API; `container.restarts` exists, off and in development           | `docker_stats`                                        | Alpha                  |
|  [09]   | Container output | Docker's `json-file` files; `local` files are framed protobuf only Docker reads        | `file_log` `container` operator, `fluent_forward`     | Beta                   |
|  [10]   | Machine logs     | The systemd journal, dockerd and the kernel among it                                   | `journald`, running the host's `journalctl`           | Alpha                  |
|  [11]   | Daemons          | `logs/<name>.log` of the engine's folder (decision [236])                              | `file_log`                                            | Beta                   |
|  [12]   | Routes           | HTTP answers and certificates                                                          | `http_check`, `httpcheck.tls.cert_remaining` optional | Alpha, development     |
|  [13]   | Queues           | `pgmq.metrics_all()` over SQL                                                          | `sql_query`                                           | Alpha                  |
|  [14]   | Cluster nodes    | `/var/log/pods/<ns>_<pod>_<uid>/<container>/<n>.log`, kubelet statistics               | `file_log` `container` operator, `kubelet_stats`      | Beta                   |

Facts behind those rows:
- No contrib receiver reads container logs through Docker's API: requests #31597 and #38038 closed as not planned, and a maintainer pointed to the `fluentd` driver feeding `fluent_forward`
- Docker's `local` driver writes a length, a `logdriver.LogEntry` protobuf, and the length again, gzipping rotated files (`moby/moby@docker-v29.10.1:daemon/logger/local/doc.go#L3-L8`), and the stanza `container` parser knows `docker` JSON, `crio`, and `containerd` alone (`pkg/stanza/operator/parser/container/parser.go#L28-L30`)
- Docker turns on dual logging for any driver that cannot read logs back, writing `container-cached.log` with `cache-max-size` 20m and `cache-max-file` 5 by default (`daemon/container/container.go#L503-L515`, `dual-logging.md#L122-L127`)
- `fluentd-async` defaults to false, and without it a container whose daemon cannot reach the address stops at once (`fluentd.md#L76-L79`); with it `fluentd-buffer-limit` holds up to 1,048,576 events a container in `dockerd`'s own memory, which no container limit bounds [R1]
- The `journald` receiver "requires the journalctl binary" that "should match the host system" and takes `root_path` and `journalctl_path` (`receiver/journaldreceiver/README.md#L25-L27,L58-L59`), so the contrib image, `FROM scratch`, runs the host's own `journalctl` through the root it already mounts for `host_metrics` [R3]
- `postgresql` queries `pg_stat_database`, `pg_stat_user_tables`, `pg_stat_bgwriter`, `pg_stat_checkpointer`, `pg_stat_statements`, `pg_locks`, and others, and none of 19's new views (`pg_stat_lock`, `pg_stat_recovery`, `pg_stat_autovacuum_scores`)
- The `container` operator over Docker's `/var/lib/docker/containers/<id>/<id>-json.log` paths logs "failed to detect a valid log path" for every entry under its default `add_metadata_from_filepath: true`, which parses Kubernetes pod paths, and a Collector whose `include` covers its own container reads that error back as a new entry; `add_metadata_from_filepath: false` with `exclude: ['/var/lib/docker/containers/${env:HOSTNAME}*/*']` ended both, Docker setting `HOSTNAME` to the container's short id [L7]
- Every component type was renamed at v0.166.0 with the old name kept as an alias (`otlphttp` is `otlp_http`, `filelog` is `file_log`, `hostmetrics` is `host_metrics`), and 0.165.0 already warns on each old name [T2]
- Alloy v1.22.0 holds no `host_metrics`, `docker_stats`, `journald`, `postgresql`, or `redis` among its `otelcol.receiver.*` components and serves those through `prometheus.exporter.*`, while it reads the journal without `journalctl` through libsystemd and Docker logs through Docker's API
- Vector v0.62.0 reads Docker logs through Docker's API with `bollard` and host metrics natively, its `opentelemetry` source marks metrics and traces experimental, and its sink takes events already in OTLP's shape

### [04.3]-[MEASURED]

Memory measured here in MiB, working set then `VmRSS`, idle after 60 to 120 s and at the end of the load of the opening paragraph:

| [INDEX] | [MEMBER]                                         | [IDLE]                 | [LOADED]              | [TRIAL] |
| :-----: | :----------------------------------------------- | :--------------------- | :-------------------- | :-----: |
|  [01]   | Collector contrib 0.165.0, `otlp_http` exporter  | 57 to 126, 206 to 215  | 76 to 145, 222 to 229 |  [T2]   |
|  [02]   | Collector contrib 0.165.0, `clickhouse` exporter | 234, 221               | 242, 228              |  [T3]   |
|  [03]   | Alloy v1.22.0                                    | 48 to 50, 198          | Not run               |  [T10]  |
|  [04]   | Vector v0.62.0, distroless                       | 64, 62                 | Not run               |  [T10]  |
|  [05]   | VictoriaMetrics v1.157.0                         | 8 to 50, 20 to 48      | 42 to 46, 55          |  [T2]   |
|  [06]   | VictoriaLogs v1.54.0                             | 3 to 16, 12 to 13      | 45, 53                |  [T2]   |
|  [07]   | VictoriaTraces v0.13.0                           | 3 to 15, 12 to 14      | 63 to 64, 71          |  [T2]   |
|  [08]   | ClickHouse v26.11.1.2942, default configuration  | 721 to 764, 687 to 714 | 900 to 938, 855       |  [T3]   |
|  [09]   | ClickStack all-in-one 2.47.0                     | 1,352, 1,427           | Not run               |  [T7]   |
|  [10]   | OpenObserve v1.2.0, local mode                   | 443, 376               | 461 to 462, 388       |  [T8]   |
|  [11]   | GreptimeDB v1.3.1, standalone                    | 141, 189               | 197 to 201, 252       |  [T9]   |
|  [12]   | `grafana/otel-lgtm` 0.41.1, whole                | 1,212 to 1,240, 1,377  | 1,185 to 1,189, 1,542 |  [T4]   |
|  [13]   | Grafana 13.3.2, three datasources                | 534, 749               | Not run               |  [T5]   |
|  [14]   | Grafana 13.3.2, unused plugins disabled          | 222, 433               | Not run               |  [T5]   |
|  [15]   | Perses v0.55.1                                   | 86, 96                 | Not run               |  [T6]   |
|  [16]   | vmalert v1.157.0                                 | 3, 16                  | Not run               |  [T6]   |
|  [17]   | Alertmanager v0.35.1                             | 12, 35                 | Not run               |  [T6]   |
|  [18]   | Collector contrib 0.166.0, `local` receivers     | 71, 230                | 75, 233               |  [L3]   |
|  [19]   | Collector by `ocb` v0.166.0, `local` receivers   | 39, 112                | 44, 117               |  [L3]   |
|  [20]   | Collector `otlp` distribution 0.166.0            | 7, 28                  | Not run               |  [L3]   |
|  [21]   | Collector contrib 0.166.0, the same three parts  | 42, 193                | Not run               |  [L3]   |
|  [22]   | Grafana 13.3.2, three backends                   | 198, 423               | Not run               |  [L1]   |
|  [23]   | Aspire dashboard 13.6.5                          | 60, 131                | 90, 163               |  [L8]   |

Trials, each in containers named `zirbana-trial-observation-*` on one Docker network:
- [T1]: a container on Docker's `fluentd` driver at `127.0.0.1:24224` with `fluentd-async=true`, `tag` and `labels` set, into the contrib Collector's `fluent_forward`: every line arrived with `container_id`, `container_name`, `source`, `fluent.tag`, and the label; `docker logs` read the same lines from the dual-logging cache; the container started with no Collector up; lines written while the Collector was stopped arrived after it started
- [T2]: the Collector of section 05.2's receivers exporting through one `otlp_http` with a path per signal to the three Victoria stores; after the load VictoriaMetrics held 751 series, VictoriaLogs 16,627 records, and VictoriaTraces the service `checkout`
- [T3]: ClickHouse alone, then fed by the contrib `clickhouse` exporter with `create_schema: true`; CPU reached 189 percent under the load, and afterwards `system.text_log` (1.02 MiB) and `system.trace_log` (450 KiB) outweighed `otel_traces` (513 KiB)
- [T4]: `grafana/otel-lgtm` fed by an outer Collector; under load its processes held Grafana 361, its own Collector 231, Tempo 188, Loki 138, Pyroscope 105, Prometheus 97, and three plugin processes 113 MiB of `VmRSS`
- [T5]: Grafana with datasources provisioned over the Victoria stores, the VictoriaLogs plugin installed by `GF_PLUGINS_PREINSTALL_SYNC`, each datasource's health OK; by default it started 16 plugin backends of 24 to 37 MiB each (CloudWatch, Elasticsearch, MSSQL, Stackdriver among them), and `GF_PLUGINS_DISABLE_PLUGINS` naming the unused ones left 7 processes
- [T6]: Perses, vmalert with one rule group of each type, and Alertmanager; vmalert with one `-datasource.url` failed its `vlogs` group against VictoriaMetrics, so each store's rules take a vmalert of their own
- [T7]: ClickStack's all-in-one idle: ClickHouse 749, two Node API processes 168 and 131, `next-server` 116, its Collector 116 MiB of `VmRSS`
- [T8]: and [T9]: OpenObserve and GreptimeDB fed by the same Collector over OTLP HTTP, no export failing
- [T10]: Alloy with an OTLP receiver, `prometheus.exporter.unix`, and `loki.source.docker`, refusing `otelcol.exporter.debug` as experimental below its default stability level, and Vector with `opentelemetry`, `host_metrics`, and `docker_logs` sources
- [T11]: the `postgresql` receiver against `postgres:19` (19.0-2.pgdg13+1) as a role `IN ROLE pg_monitor` read backends, bgwriter, commits, sizes, and tables; the `redis` receiver against `valkey/valkey:9.2.0` as an ACL user `-@all +info` read 26 `redis.*` metrics; Traefik v3.8.0 with `metrics.otlp.http` and `tracing.otlp.http` sent `http.server.request.duration`, its `traefik_*` metrics, and one span per request with `error.type`
- [T12]: an ES module server on `node:26-slim` (Node 26.13.1) with the Operator's `autoinstrumentation-nodejs:0.83.1` layer (68 MB) copied in: `--require …/autoinstrumentation.js` sent 3 client spans and no server span, and `--experimental-loader` with `--import …/dist/register.mjs` sent 3 server, 3 client, and 1 internal span
- [T13]: `python:3.15-slim` (Python 3.15.2) with the Operator's `autoinstrumentation-python:0.66b2-6` layer (24 MB) on `PYTHONPATH` sent a client span for each of 3 `urllib` calls, with no package installed in the app
- [T14]: an ASP.NET Core app made by `dotnet new web` on the .NET 11.0.100 SDK image, run with the Operator's `autoinstrumentation-dotnet:1.20.0` layer (112 MB) and the variables the Operator sets, sent a server span with `http.route` `/` for each of 3 requests
- [R1]: to [R5] ran in the second round, in containers named `zirbana-trial-observation2-*`:
  - [R1]: with the Collector stopped, a container under `--memory 64m` on the `fluentd` driver with `fluentd-async` wrote 100,000 lines of 1 KiB; the container held 416 KiB and `dockerd` grew from 176 to 350 MiB, and all 100,001 lines arrived once the Collector started, as 10,001 of 10,001 did with it up
  - [R2]: the same outage on the `json-file` driver read by `file_log` with the `container` operator and a `file_storage` offset delivered 100,001 of 100,001 lines, `dockerd` grew 1.5 MiB, labels and `tag` arrived as `attrs`, and `docker logs` read the file itself
  - [R3]: the contrib 0.165.0 image with `journald` set to `root_path: /hostfs` and `journalctl_path: /usr/bin/journalctl` read the guest's journal, `dockerd` lines included, under systemd 255
  - [R4]: VictoriaMetrics v1.157.0 stored OTLP `http.server.request.duration` as `http.server.request.Histogram_bucket` and `http.server.request.Sum`, and under `-opentelemetry.usePrometheusNaming` as `http_server_request_Histogram_bucket` and `http_server_request_Sum_total`
  - [R5]: a container on the project's one Docker network wrote a series into VictoriaMetrics and deleted it through `POST /api/v1/admin/tsdb/delete_series` (204), since `-deleteAuthKey` is empty by default (`app/vmselect/main.go#L36,L407`), where VictoriaLogs keeps `-delete.enable=false`
- [L1]: to [L9] ran in the third round, for `local`, each reading memory through `meter.sh` (`docker stats`, then `anon` and `file` of `/sys/fs/cgroup/docker/<id>/memory.stat`, then `VmRSS` and `RssAnon` summed over its `cgroup.procs`), with the dev load of 10 traces of 3 spans, 10 log records, and 1 metric a second from `telemetrygen` v0.166.0 run under `--log-driver none`:
  - [L1]: the present draft (contrib 0.166.0 `-arm64` with `host_metrics`, `docker_stats`, `file_log`, and `exceptions`, the three stores unbounded, Grafana 13.3.2 with the twelve unused plugin backends disabled) idled at VictoriaMetrics 34, VictoriaLogs 49, VictoriaTraces 3, Collector 73, and Grafana 198 MiB of working set, 340 of `anon`, and 780 of `VmRSS`; Grafana ran its own process at 365 MiB of `VmRSS` and the Prometheus, Jaeger, and VictoriaLogs plugin backends at 23 to 26 each
  - [L2]: the session form (no `host_metrics`, each store under `--memory 128m` with `-retentionPeriod=7d`, `-retention.maxDiskSpaceUsageBytes=1GiB` on VictoriaLogs and VictoriaTraces, the Collector under `--memory 160m` and `GOMEMLIMIT=120MiB`, no Grafana) idled at 140 MiB of working set, 132 of `anon`, and 337 of `VmRSS`
  - [L3]: `ocb` v0.166.0 built the sixteen components of section 05.2 and the two config providers into a static `linux/arm64` binary of 155,582,624 bytes (42,249,199 gzipped) in 146 s on this Mac; on the session form's configuration it idled at 39 MiB of working set, 37 of `anon`, and 112 of `VmRSS` where the contrib image idled at 71, 68, and 230, and on a configuration of `otlp` in and `otlp_http` out the `otlp` distribution idled at 7, 6, and 28 where contrib idled at 42, 37, and 193
  - [L4]: the session form with the `ocb` Collector under the dev load held 97 MiB of working set, 90 of `anon`, and 206 of `VmRSS` after two minutes, against 135, 125, and 327 for the draft's Collector and stores under the same load
  - [L5]: with images present, four parallel `docker run` calls of the session form reached every health check in 0.39 s, the same four one after another in 0.91 s, and Grafana answered `/api/health` 2.77 s after `docker start` on an empty volume and 0.94 s on its kept one; compressed downloads are 104 MB for contrib, 17, 12, and 12 for the three stores, and 467 for Grafana, which takes 1.89 GiB unpacked, and the VictoriaLogs plugin's release zip of 79 MB holds every platform's backend and unpacks to 332 MB
  - [L6]: Node 26.13.1 on macOS ran an ES module server with the Linux layer `autoinstrumentation-nodejs:0.83.1` unchanged through `--experimental-loader …/hook.mjs` and `--import …/register.mjs`, and VictoriaTraces held its server and client spans with statuses 200 and 500 and VictoriaMetrics `http_server_request_duration_seconds` and `nodejs_eventloop_*`, sent to `127.0.0.1:24318` published from the guest; Python 3.15.2 on macOS with the Linux layer `autoinstrumentation-python:0.66b2-6` on `PYTHONPATH` sent 3 client spans, its `wrapt`, `google._upb`, `psutil`, and `charset_normalizer` modules built for `aarch64-linux-gnu` left unloaded
  - [L7]: the draft's `file_log` logged 1,688 "failed to detect a valid log path" errors in its first 10 minutes and read them back from its own file, and records arrived with an empty stream; the two settings of section 04.2 left none
  - [L8]: Aspire's dashboard image `latest` (13.6.5, built 2026-11-17) idled at 60 MiB of working set, 58 of `anon`, and 131 of `VmRSS`, and held 90, 87, and 163 after 10 minutes of the dev load, answering 0.27 s after `docker run`
  - [L9]: after 60 minutes of the dev load: the session form held 140 MiB of working set, 131 of `anon`, and 248 of `VmRSS` (Collector 45, VictoriaMetrics 46, VictoriaLogs 20, VictoriaTraces 28 of working set), the draft's Collector and stores 191, 179, and 383, which Grafana's 198 brings to about 389; `docker system df -v` gave the session form's volumes 4.9 MB, VictoriaLogs answered 36,002 records of `api`, and VictoriaMetrics 637 series

### [04.4]-[HOSTED]

Vendors a hosted form reaches, from each pricing page and OTLP guide read on 2026-11-24:

| [INDEX] | [VENDOR]         | [FREE_TIER]                                                        | [OTLP_ENDPOINT]                                                    | [AUTH]                       | [PAID_ENTRY]                  |
| :-----: | :--------------- | :----------------------------------------------------------------- | :----------------------------------------------------------------- | :--------------------------- | :---------------------------- |
|  [01]   | Grafana Cloud    | 10k series, 50 GB each of logs, traces, profiles, 14 days, 3 users | `https://otlp-gateway-<region>.grafana.net/otlp/v1/<signal>`, HTTP | Basic `<instance>:<token>`   | $19 a month and usage         |
|  [02]   | Honeycomb        | 20M events, 100M metric points, 2 triggers                         | `api.honeycomb.io:443` gRPC or HTTP, EU `api.eu1.honeycomb.io`     | `x-honeycomb-team`           | $150 a month                  |
|  [03]   | Datadog          | None on its pricing page                                           | `https://otlp.datadoghq.com/v1/<signal>`, HTTP alone, no Agent     | `dd-api-key`                 | $15 a host and $0.10 a GB     |
|  [04]   | Axiom            | 500 GB loaded, 25 GB kept, 30 days                                 | `https://<edge>/v1/<signal>`                                       | Bearer and `x-axiom-dataset` | $25 a month and usage         |
|  [05]   | ClickHouse Cloud | $300 credit for 30 days; Observability in beta                     | A managed endpoint per service                                     | Unverified                   | $0.10 a GB in the beta        |
|  [06]   | Dash0            | 14-day trial                                                       | `https://ingress.<region>.<cloud>.dash0.com/v1/<signal>`           | Bearer                       | $0.06 a million spans or logs |
|  [07]   | Better Stack     | 3 GB logs and traces kept 3 days, 30 GB metrics, 10 monitors       | `https://<host>/v1/<signal>` or gRPC on 443                        | Bearer                       | $30 a month (EU)              |
|  [08]   | SigNoz Cloud     | 30-day trial                                                       | `ingest.<region>.signoz.cloud:443`                                 | Unverified                   | $49 a month                   |

- Every vendor takes OTLP over HTTP, so a hosted form is one `otlp_http` exporter of the machine's Collector with an endpoint and a header, and every app's variables stay as they were
- Grafana Cloud alone is free for a team of three at production use, and takes Grafana's own provisioned dashboards and alert rules through its HTTP API; its metric queries match VictoriaMetrics' only once the engine sets both stores to one naming of OTLP metrics, since VictoriaMetrics stored `http.server.request.Histogram_bucket` by default and `http_server_request_Histogram_bucket` under `-opentelemetry.usePrometheusNaming` while Mimir 3.2.6 escapes to underscores with no suffix by default (`mimir@mimir-3.2.6:pkg/util/validation/limits.go#L391,L398`) [R4], and its logs and traces answer LogQL and TraceQL where the default answers LogsQL and Jaeger's API
- Datadog, Honeycomb, Axiom, and Dash0 each take their own dashboard and alert model, so each is a vendor module with its own renderer of section 05.3's derived set

## [05]-[QUESTIONS]

### [05.1]-[WHAT_REPORTS]

What each OpenTelemetry SDK reads with no code, at its newest release:

| [INDEX] | [SDK]                                          | [RELEASE]           | [ENDPOINT_AND_HEADERS]                                               | [NAME_AND_ATTRIBUTES]                           | [DEFAULT_PROTOCOL]         |
| :-----: | :--------------------------------------------- | :------------------ | :------------------------------------------------------------------- | :---------------------------------------------- | :------------------------- |
|  [01]   | `@opentelemetry/sdk-node`                      | 0.301.2, 2026-11-12 | `OTEL_EXPORTER_OTLP_*` and per-signal forms                          | `OTEL_SERVICE_NAME`, `OTEL_RESOURCE_ATTRIBUTES` | `http/protobuf`, 4318      |
|  [02]   | `opentelemetry-sdk` (Python)                   | 1.45.2, 2026-10-29  | The same, read only through the distro or `opentelemetry-instrument` | The same                                        | `grpc`, 4317               |
|  [03]   | `OpenTelemetry.Exporter.OpenTelemetryProtocol` | 1.21.0, 2026-11-11  | The same, through `IConfiguration` then the environment              | The same                                        | `grpc`, 4317               |
|  [04]   | `opentelemetry-otlp` (Rust)                    | 0.33.1, 2026-10-09  | The same                                                             | The same                                        | `http/protobuf` by feature |

- No SDK accepts a prefix or another name: JavaScript reads `process.env[key]` literally (`opentelemetry-js@experimental/v0.301.2:packages/opentelemetry-core/src/platform/node/environment.ts#L41`), and Python and Rust read the fixed names
- Python and .NET default to gRPC on 4317 and JavaScript and Rust to HTTP on 4318, so the engine states `OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf` for one form across four languages, and HTTP is the one protocol every store and vendor of sections 04.3 and 04.4 accepts
- Declarative configuration (`OTEL_CONFIG_FILE`, schema v1.2.0 of 2026-09-11) is read by JavaScript's `startNodeSdk()` alone, by Python with an alpha package, by neither the .NET SDK's release nor Rust, and the specification still marks it Development, so variables are the one form all four read
- Decision [45] (`BRIEF:279`) names connection values and settings, and `DESIGN:202` holds them under `ZIRBANA_` to keep clear of an app's own names; `OTEL_*` is neither: it is the configuration of a library whose standard fixes the names, and a prefixed endpoint makes every app wire its exporter by hand (`coverage.md` section 04.1 facts)

Zero-code instrumentation each base can take, and what the OpenTelemetry Operator v0.163.0 injects for it (`opentelemetry-operator@v0.163.0:internal/instrumentation/*.go`):

| [INDEX] | [BASE]   | [PACKAGE]                                          | [RUNTIME_STATED]                                                   | [OPERATOR_SETS]                                                                                          |
| :-----: | :------- | :------------------------------------------------- | :----------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------- |
|  [01]   | `node`   | `@opentelemetry/auto-instrumentations-node` 0.83.1 | Node 22.15 to 26 in CI                                             | `NODE_OPTIONS=--require …/autoinstrumentation.js`, the CommonJS `register`, image on `node:26.13.0`      |
|  [02]   | `python` | `opentelemetry-distro` 0.66b2                      | Classifiers stop at 3.14; the Operator's layer ran on 3.15.2 [T13] | `PYTHONPATH` to the `sitecustomize` folder, protocol `http/protobuf`                                     |
|  [03]   | `dotnet` | `opentelemetry-dotnet-instrumentation` v1.20.0     | "Support for .NET 11" (`CHANGELOG.md#L26`), ran on 11.0.100 [T14]  | `CORECLR_ENABLE_PROFILING`, `CORECLR_PROFILER`, `_PATH`, `DOTNET_STARTUP_HOOKS`, `OTEL_DOTNET_AUTO_HOME` |
|  [04]   | `rust`   | None exists in OpenTelemetry Rust                  | None                                                               | None                                                                                                     |

- An ES module app needs `--experimental-loader=@opentelemetry/instrumentation/hook.mjs --import …/register` (`opentelemetry-js:doc/esm-support.md#L65-L80`): on Node 26.13.1 the Operator's `--require` form gave an ES module server its outgoing `fetch` spans and no server span, and the loader with `--import` gave both [T12], and `--experimental-loader` warns as experimental, `module.register()` warns `DEP0205` in favor of `module.registerHooks()`, and the layer's `register.mjs` starts the SDK and registers no hook, so `--import` of it alone gave client spans only; `--import` of `import-in-the-middle`'s `register-hooks.mjs` (3.6.0 in the layer, 3.7.0 of 2026-11-24 newest), which calls `module.registerHooks`, before `register.mjs` gave 3 server and 3 client spans with no warning (second round)
- Python's layer shadows an app's own packages: the Operator prepends it to `PYTHONPATH` (`opentelemetry-operator@v0.163.0:internal/instrumentation/python.go#L22-L23,L63-L66`), ahead of site-packages, and it holds `requests`, `urllib3`, `protobuf`, `certifi`, `idna`, `packaging`, `typing_extensions`, `asgiref`, `psutil`, `wrapt`, and `charset_normalizer`, so an app pinning `urllib3==1.26.20`, `requests==2.31.0`, and `protobuf==5.29.3` imported 2.8.0, 2.34.2, and 7.36.2 from the layer, and its native modules are built for CPython 3.15 alone (second round); the base therefore resolves the layer's packages per app with its lockfile as constraints and its Python's minor version, and only the layer's `sitecustomize` folder precedes site-packages
- OBI v1.0.0 instruments HTTP, gRPC, PostgreSQL, Redis, Kafka, and more in any language at the network, Rust included, needs Linux 5.8 with BTF and `CAP_BPF`, `CAP_PERFMON`, `CAP_SYS_PTRACE` and others, propagates context only over plaintext by headers, and names OpenSSL and Go's TLS for encrypted capture, not rustls
- A Rust app gets, with no code of its own: its logs through join [03], its container's statistics, and for each routed process Traefik's per-router request metrics and the root span of each request; spans inside it need its own `opentelemetry-otlp` setup, which reads the same variables with no value written
- The worker library already opens each handler's span through each language's OpenTelemetry API from `traceparent` (`SHAPE:566`), so worker spans join a request's trace with nothing added

Semantic conventions v1.45.0 that derived dashboards and rules read:
- `http.server.request.duration` and `http.route` are Stable (`semantic-conventions@v1.45.0:docs/http/http-metrics.md#L60,L85`), as are database spans and `db.client.operation.duration`
- Messaging spans and `messaging.process.duration` are Development, so worker metrics keep names the worker library fixes until they stabilize
- Exceptions on span events are Deprecated and exceptions in log records Stable (`docs/exceptions/exceptions-logs.md#L7`), but no SDK or instrumentation of JavaScript, Python, or .NET at its newest tag implements `OTEL_SEMCONV_EXCEPTION_SIGNAL_OPT_IN`, and Node's instrumentations still call `span.recordException` (`instrumentation-express/src/instrumentation.ts:279,311`), so exceptions arrive as span events today
- Node's SDK starts an OTLP logs exporter by default (`opentelemetry-sdk-node/src/sdk.ts:325-329`) and Pino's instrumentation sends records while Pino writes them to standard output too, so `OTEL_LOGS_EXPORTER=none` leaves container output as the one path of every log line, the one path Rust and every part already take

The engine's own acts take `tracing-opentelemetry` 0.34.0 over `opentelemetry-otlp` 0.33.1 with `default-features = false`, `http-proto`, and `hyper-client`, a tree with no `tonic`, no `reqwest`, no `time`, and no `chrono` (probe under `<scratchpad>/agents/observation/sdk/`), on the `hyper` 1.x of ledger row [35]; trace export of that crate is still beta (`opentelemetry-otlp/CHANGELOG.md#L9`).

### [05.2]-[PIPELINE_AND_STORES]

The pipeline is the OpenTelemetry Collector, one per machine:
- It is the one program that holds every component section 04.2 needs at once: receivers `otlp`, `host_metrics`, `docker_stats`, `journald`, `file_log`, `http_check`, `postgresql`, `redis`, `prometheus`, and `sql_query`, and the `exceptions` connector (alpha) that turns span-event and log-record exceptions into one log form and a counter
- Alloy v1.22.0 embeds Collector v0.164.0 but swaps five of those receivers for Prometheus exporters, keeps its own configuration syntax, and runs a release behind; Vector v0.62.0 marks OTLP metrics and traces experimental and needs a remap into OTLP's shape before export
- The contrib image holds all of them and runs the host's `journalctl` through `root_path` [R3], but carries every other contrib component too: on the same configuration a distribution `ocb` v0.166.0 built from the sixteen components alone idled at 37 MiB of `anon` and 112 of `VmRSS` against contrib's 68 and 230, and downloads 42 MB gzipped against 104 [L3], so the catalog builds that distribution from a manifest it holds, publishes its image, and pins it by digest (decision [524]), one image for every environment
- The contrib image measured with that set and an `otlp_http` exporter idles at 57 to 126 MiB and holds 76 to 145 MiB under load [T2], and `memory_limiter` caps it at 80 percent of its container's limit
- The contrib `clickhouse` exporter alone adds about 110 MiB to the same Collector (234 MiB idle) [T3]

The store is three servers, VictoriaMetrics, VictoriaLogs, and VictoriaTraces, one each per signal, with Grafana over them, together one telemetry instance per environment:
- Each takes OTLP over HTTP at a path per signal, `/opentelemetry/v1/metrics`, `/insert/opentelemetry/v1/logs`, and `/insert/opentelemetry/v1/traces` (`VictoriaMetrics@v1.157.0:app/vminsert/main.go#L235`, `VictoriaLogs@v1.54.0:app/vlinsert/opentelemetry/opentelemetry.go#L24`, `VictoriaTraces@v0.13.0:app/vtinsert/opentelemetry/otlphttp.go#L33`), so one exporter writes all three
- VictoriaMetrics serves the Prometheus query API, so every metric panel and rule is PromQL that Grafana Cloud and any Prometheus-compatible vendor also read; VictoriaLogs serves LogsQL with live tailing; VictoriaTraces serves Jaeger's and Tempo's query APIs
- The three idle at 14 to 81 MiB together and hold about 155 MiB under the load of section 04.3, where GreptimeDB holds every signal in 141 idle and 201 loaded, OpenObserve in 443 and 462, one ClickHouse idles at 721, ClickStack's all-in-one at 1,352, Grafana's own stores (Prometheus, Loki, Tempo, Pyroscope) held 528 of `VmRSS` under load, and SigNoz states 4 GB as its minimum
- One store for every signal (ClickHouse, OpenObserve, GreptimeDB) puts three signals' disk and memory in one process; the sharing rule holds there only where the store bounds each signal's tables, which ClickHouse does by refusing inserts past `max_table_size_bytes_*` and the others do by time alone, while three servers bound each signal by its own flags (section 05.6)
- Profiles take no store: OTLP profiles are Development at `opentelemetry-proto` v1.11.1, none of the ten companies needs them in a first year (`coverage.md` section 02 row [58]), and Pyroscope or OpenObserve enters as a member when the signal is stable

What a grown company changes, as environment rows alone:
- A machine of its own for telemetry: `instances: [instance(telemetry, 'main', { on: watch })]`, with a stated move of the stores' data, or none, since telemetry is history a company can drop
- Longer history: `retention` of that instance, from which the engine sets each store's period and byte cap against the machine's disk
- A cluster: under `scheduling: 'cluster'` the Collector is a DaemonSet, and the instance takes each store's cluster form (`vminsert`, `vmselect`, `vmstorage`, and VictoriaLogs' and VictoriaTraces' own cluster modes) where its member gains one, with no row changed (Unverified: VictoriaLogs and VictoriaTraces cluster modes at these releases)
- A second region: a second environment holds its own instance; one view of both is the hosted form
- A vendor: `forms: [grafana.cloud({ stack })]`, `honeycomb.environment(...)`, or another vendor's value, each a module with its credential in the secret store, where Grafana Cloud's free tier holds the company's first year and reads the same provisioned dashboards and rules

### [05.3]-[DASHBOARDS_ALERTS_UPTIME_ERRORS]

Where dashboards and alert rules come from, each from a statement the definition already holds:

| [INDEX] | [SOURCE]           | [DASHBOARD]                                                                                  | [RULES_WITH_NO_ROW]                                                              |
| :-----: | :----------------- | :------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------- |
|  [01]   | Routed process     | Rate, errors, and duration by `http.route`, from SDK and Traefik                             | Server errors above 5 percent for 10 minutes, p99 above 2 s for 10 minutes       |
|  [02]   | Worker             | Handled, retried, and dead work, handler duration, queue depth                               | Dead work above zero, oldest message older than its `timeout` times its attempts |
|  [03]   | Part member        | One per member, written with the catalog: PostgreSQL, PgBouncer, Valkey, SeaweedFS, Traefik  | Part unreachable, connections above 80 percent, Valkey memory above 90 percent   |
|  [04]   | Machine            | CPU, memory, disk, network from `host_metrics`                                               | Disk above 85 percent, memory above 90 percent for 10 minutes                    |
|  [05]   | Container          | Memory against its limit, restarts                                                           | Memory above 90 percent of its limit, a restart loop                             |
|  [06]   | Route              | Probe answers from inside and outside, certificate days left                                 | Probe failing twice from outside, certificate under 14 days                      |
|  [07]   | Exceptions         | Counter by service and `exception.type` from the `exceptions` connector, first and last seen | A type not seen before                                                           |
|  [08]   | Engine's acts      | Annotations of every `apply`, release, and sweep                                             | An `apply` that failed                                                           |
|  [09]   | Telemetry itself   | Collector queue and refusals, each store's disk against its bound                            | No data from a machine for 5 minutes                                             |
|  [10]   | `alerts` of an app | A panel per row                                                                              | Each `above` and `below` row as stated                                           |

Thresholds of that table are the engine's defaults, the same in every environment and changed by no row today; a later field can tune them per process.

Tools that hold dashboards and alert rules, at their newest:
- Grafana v13.3.2 reads datasources, dashboards, alert rule groups, contact points, notification policies, templates, and mute timings from files under `/etc/grafana/provisioning`, YAML with `apiVersion: 1` and dashboards as JSON (`grafana@v13.3.2:docs/sources/administration/provisioning/index.md`, `.../alerting/set-up/provision-alerting-resources/file-provisioning/index.md`), so the engine writes files into a volume and no API call holds state
- Grafana's Git Sync is GA since 13.0 and polls a repository every 60 s; it would make the consumer's repository hold dashboard JSON, which `BRIEF:61` refuses, so the engine's provisioned files are the form and Git Sync stays unused
- Grafana's contact points at its pinned `grafana/alerting@71374176ca7b` are 24 types, among them email, webhook, pagerduty, slack, teams, telegram, and sns, and no GitHub type; its webhook takes `payload.template`, custom `headers`, and `authorization_scheme` with credentials (`receivers/webhook/v1/config.go#L25,L59-L69`)
- `GF_PLUGINS_PREINSTALL_SYNC` installs a plugin before start, and `victoriametrics-logs-datasource` 0.34.0 carries a commercial (partner) signature, so the catalog image bakes it in and a start needs no network
- Perses v0.55.1 reads dashboards from files and an API, holds VictoriaLogs, Tempo, Loki, and ClickHouse plugins, and evaluates no alert, so it needs vmalert and Alertmanager beside it, three processes where Grafana is one
- ClickStack 2.47.0 alerts through webhooks alone (Slack, generic, incident.io) and has no file provisioning, and SigNoz v0.151.0 has eleven channels and an API with no file provisioning; each draws only its own ClickHouse

Where an alert goes:
- With no `alerts` row an environment's Grafana sends each alert as a `workflow_dispatch` of the generated workflow file (decision [24]) through its webhook's `payload.template`, with inputs holding the alert's fingerprint, state, and text, and that workflow's one added job, `zirbana alert`, opens an issue keyed by the fingerprint, assigns it to the account's people, comments on a repeat, and closes it on resolve
- `workflow_dispatch` needs a fine-grained token with Actions write alone, takes up to 25 inputs, and returns the run's id, where `repository_dispatch` needs Contents write, which can push code (GitHub's REST reference and fine-grained permission table, read in the second round)
- GitHub mails an issue to its assignees and to every watcher, and GitHub Mobile pushes assignments, mentions, review requests, and deployment approvals alone, so the job assigns each alert issue to reach a person's phone; the company with no money signs up for nothing and holds no SMTP
- A run of that job costs one Actions minute on a private repository, from the Free plan's $12 of compute a month (about 2,000 Linux minutes), and nothing on a public one
- With rows, each value is a contact point: `mail(address)` needs the mail category of decision [72] for its SMTP, `webhook(url)` is Grafana's webhook, and a vendor module's value (`pagerduty.service`) takes its key from the secret store; PagerDuty's free plan holds 5 users and 100 SMS or calls, Events API v2 at `https://events.pagerduty.com/v2/enqueue`
- Opsgenie stopped selling on 2025-06-04 and deletes data on 2027-04-05, and Grafana OnCall OSS was archived on 2026-03-24 (`backend-map.md` section 09), so neither is a member

How a route is probed:
- Inside: every machine's Collector probes every route of its environment through `http_check` every 30 s, so with two machines each sees the other's routes fail, and `httpcheck.tls.cert_remaining` (development, off by default) gives certificate days
- Outside: a probe that runs on the machine it watches cannot report that machine down, and on one machine the store and Grafana go down with it
- The outside probe is the uptime category's hosted form, resolved to the account vendor that offers scheduled compute, as `hosting: 'vendor'` resolves a category (`SHAPE:159`): a Cloudflare Worker with a cron trigger where the account's DNS vendor is Cloudflare, and a scheduled job of the generated workflow otherwise
- Cloudflare's Workers Free plan holds 5 cron triggers an account, a trigger every minute, 10 ms of CPU a run with time waiting on `fetch` uncounted, 50 subrequests a run, and 100,000 requests a day (`developers.cloudflare.com/workers/platform/limits/`)
- GitHub's schedules run every 5 minutes at the shortest, are delayed or dropped under load, and stop in a public repository after 60 days with no activity, so the code host's form probes every 5 minutes on a public repository and every 30 on a private one, inside the free compute
- Either form reports a failure through the same `workflow_dispatch` as Grafana, so an outside failure opens an issue with no store up
- A backend with no zone has no route to probe, and the scheduled drift run of decision [24] already fails when a machine does not answer
- Grafana Synthetic Monitoring (100k runs a month free), UptimeRobot (50 monitors at 5 minutes, commercial use allowed), Checkly, Better Stack, and Healthchecks.io each need an account, so they are `forms` values a grown company names, and Gatus v5.38.0 and Uptime Kuma 2.5.12 are members that run inside the machine they would watch

Error tracking:
- Exceptions arrive today as span events, since no SDK or instrumentation implements the opt-in to log records (section 05.1), and the contrib `exceptions` connector at v0.166.0 (alpha, traces and logs to logs and metrics) turns both forms into one log record with `exception.type`, `exception.message`, and `exception.stacktrace`, and a counter by service and `exception.type`
- Grouping is that counter, so the errors panel and the rule for a type not seen before are PromQL that every metric store and vendor reads, and the record with its stack sits in the logs store; a new type fires an alert whose issue carries the stack, its count, and its first and last time, so a group's lifecycle (assign, close, reopen on recurrence) is the repository's issue
- Sentry self-hosted 26.11.0 refuses to install under 14,000 MB of memory and 4 CPUs, or 7,000 MB and 2 CPUs with `COMPOSE_PROFILES=errors-only` (`getsentry/self-hosted@26.11.0:install/_min-requirements.sh#L13-L17`), runs 53 services (28 errors-only), and takes errors only as Sentry envelopes from an SDK holding a DSN, a second protocol `BRIEF:225` refuses
- GlitchTip v7.0.0 needs PostgreSQL 15 and 256 to 512 MB, and its OTLP endpoint `POST /v1/logs` stores log records in its log view and makes no issue of an exception (`glitchtip-backend@v7.0.0:apps/event_ingest/otlp_views.py`, `otlp.py` names no exception), so it groups only Sentry envelopes
- Bugsink 2.6.3 is PolyForm Shield, source-available, with no OTLP code in its tree
- SigNoz groups exceptions from span events by `groupID` with first and last seen (`signoz@v0.151.0:pkg/query-service/app/clickhouseReader/reader.go#L2220-L2253`), the deprecated form, and ClickStack groups errors only at query time inside its MCP tool

### [05.4]-[READING]

What a person and an agent do with it:
- `zirbana connect telemetry` (an act of `SHAPE:393`, whose client of a part is here a browser) holds an SSH forward to the environment's Grafana, prints `http://127.0.0.1:<port>`, and opens it; Grafana and the three stores sit on a Docker network of their own that apps do not join (join [03] of section 03), publish no host port, and Grafana runs with anonymous Editor access there, so who can read telemetry is who can reach the machine's key in the secret store, the same rule as `connect` to a database
- On the project's one Docker network of decision [216] any app container could reach Grafana as Editor and delete VictoriaMetrics series, since `-deleteAuthKey` is empty by default [R5], so the network of its own is the bound, and the engine sets `-deleteAuthKey` from the secret store besides
- Under a hosted form the same act prints the vendor's URL, where people sign in with that vendor's accounts
- On `local` the same act starts Grafana where none runs, pulling its image at the first start, holds a forward to it from `127.0.0.1` as on a machine, so its traffic renews Grafana's `expiring('1h', { renew: 'activity' })`, and Grafana stops at that deadline or at session end [L5]
- `zirbana logs <name>` (`SHAPE:394`) reads the store over that forward, for a machine, part, app, process, or daemon of any machine of the environment, every replica merged, with `--since` and `--follow` through VictoriaLogs' live tailing; Docker's own log file, the journal, and a daemon's file of phase [07] S16 stay the source only for the telemetry instance's own containers and the Collector, which cannot report a failure of themselves
- An agent reads through the MCP of phase [09] the same names a person types: `logs`, and tools that answer by name with data (the derived panels of an app or part as numbers, the firing alerts of an environment, the exception groups of an app, the traces of a route above a duration), each a query the engine writes in the store's own language, so a hosted form changes no tool, with one `query` tool taking that store's language for what no name covers
- VictoriaMetrics publishes MCP servers for each store and Grafana publishes `mcp-grafana`, each a second server a consumer would run; the engine's own MCP covers the same reads by name

### [05.5]-[ANALYTICAL]

`DESIGN:232` makes ClickHouse the analytical member an app requests, and `DESIGN:239` and `DESIGN:252` make it the telemetry store too. Held against the sharing rule (`queue-model.md` section 05):

| [INDEX] | [SHARED_THING] | [CLICKHOUSE_BOUND]                                                                                 | [REACHES_THE_OTHER]                                    |
| :-----: | :------------- | :------------------------------------------------------------------------------------------------- | :----------------------------------------------------- |
|  [01]   | Memory         | `max_memory_usage_for_user` per user; workload memory reservation experimental and skipping merges | Bounded per user for queries, not for merges           |
|  [02]   | Disk           | `max_table_size_bytes_*` per table, new in 26.9, refusing inserts; nothing per database            | A telemetry burst fills the disk the app's tables need |
|  [03]   | System logs    | Every `<ttl>` of a system log commented out in the shipped `config.xml`                            | Server-wide growth no user owns                        |
|  [04]   | Restore point  | One per server                                                                                     | A restore of one returns both                          |

- Telemetry and an app's analytical data fail the measure on one server, so they would be two instances of the member, never one
- With the Victoria stores as telemetry's default (section 05.2), the question leaves: telemetry and the analytical request are two members, ClickHouse holds only what apps request, and `DESIGN:252` changes
- An app's analytical request stays `needs: { events: clickhouse() }` with a database and user per request on an instance per environment, outside this topic's phase; two apps' analytical databases on one server meet row [02] as two apps' PostgreSQL databases meet `queue-model.md` section 05 row [05]
- ClickHouse's own guide asks 32 GB, warns of memory errors under 16 GB, and serves 2 GB only tuned at a low ingest (`ClickHouse@v26.11.1.2942-stable:docs/guides/oss/best-practices/tips.mdx#L41-L58`), and the idle server measured 721 MiB [T3], so the company with no money meets ClickHouse only when an app asks for one

### [05.6]-[SHARING]

Where the sharing rule bites in this topic, each with the bound that holds it:

| [INDEX] | [SHARING]                                   | [BOUND]                                                                                                                                               | [HOLDS]                                                  |
| :-----: | :------------------------------------------ | :---------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------- |
|  [01]   | Logs, metrics, traces of one environment    | Three servers, each with its own disk bound and process                                                                                               | Yes                                                      |
|  [02]   | Telemetry stores and PostgreSQL on one disk | `-retention.maxDiskUsagePercent` on VictoriaLogs and VictoriaTraces; on VictoriaMetrics `-retentionPeriod` and `-storage.minFreeDiskSpaceBytes` alone | Yes, with the floor set from the machine's disk          |
|  [03]   | Telemetry stores and every part's memory    | `-memory.allowedPercent` bounds caches only, so each container's memory limit of `DESIGN:529` bounds the process                                      | Yes, by the limit                                        |
|  [04]   | Collector and the apps of its machine       | `memory_limiter` at 80 percent of the container's limit, refusing before the limit kills it                                                           | Yes                                                      |
|  [05]   | Two apps' telemetry in one store            | VictoriaLogs and VictoriaTraces read `AccountID` and `ProjectID` but bound no tenant; each container's log file is capped at its source               | Logs at the source; metrics and traces unbounded per app |
|  [06]   | Two environments                            | Each environment holds its own instance, and no instance serves another                                                                               | Yes                                                      |
|  [07]   | Telemetry and an app's analytical store     | Two members (section 05.5)                                                                                                                            | Yes                                                      |

- Row [02]'s VictoriaMetrics has no size-based retention in single-node (`VictoriaMetrics@v1.157.0:app/vmstorage/main.go#L30,L78`), and at the floor it stops accepting data where VictoriaLogs and VictoriaTraces drop their oldest partitions, keeping the last two days (`VictoriaLogs@v1.54.0:docs/victorialogs/README.md#L154-L211`)
- Row [05] is one capability of the environment, as decision [264]'s cache shares one eviction by contract: telemetry promises recent history, not a share per app; no Collector component bounds one app's rate (`memory_limiter` refuses data for the whole Collector at its soft limit, `processor/memorylimiterprocessor/README.md#L36-L37`, and contrib v0.166.0 holds no rate limit), so the bounds are each container's `json-file` `max-size` times `max-file` for logs and the `cardinality_guardian` processor (alpha) for a metric label that grows

### [05.7]-[COMPANIES]

The ten companies of `coverage.md` section 01, what each observes in its first year, and what serves it with no second file and no code moved:

| [INDEX] | [COMPANY]          | [OBSERVES]                                                    | [SERVED_BY]                                                                                                     |
| :-----: | :----------------- | :------------------------------------------------------------ | :-------------------------------------------------------------------------------------------------------------- |
|  [01]   | Marketplace        | Failure rate per payment method and webhook, composite alerts | Route rules, and `above` rows of the app on its own counters                                                    |
|  [02]   | Tenant SaaS        | Query plan flips, connection recycling, then an EU region     | PostgreSQL dashboard with `pg_stat_statements`, PgBouncer's; the EU environment holds its own instance          |
|  [03]   | AI product         | Model call traces, cost per key, time to first token          | Traces through Python's zero-code layer and GenAI instrumentations; cost per key unserved                       |
|  [04]   | Ledger             | Balances past clearing time, queue lag, lock waits            | `above` rows, queue depth by `sql_query`, `pg_locks`; 19's `pg_stat_lock` unread by the receiver                |
|  [05]   | Device fleet       | Connection and stream errors per device, broker health        | Logs and stream lag; the broker is outside the catalog, so its metrics are unserved                             |
|  [06]   | Media pipeline     | Cost per rendition, worker backlog, spot interruptions        | Worker dashboards; cost and spot events unserved                                                                |
|  [07]   | Analytics product  | Ingest lag, ClickHouse health                                 | Worker and route rules; its ClickHouse is an app request with its member's dashboard                            |
|  [08]   | Mobile backend     | Push fan-out, upload limits                                   | Worker dashboards and route rules                                                                               |
|  [09]   | Shop               | W3C trace context, dashboards across regions with alerts      | Traces end to end; one view across regions needs the hosted form, since each environment holds its own instance |
|  [10]   | Developer platform | SLO-watched rollouts, a status page, webhook delivery         | Release annotations and route rules; a public status page is unserved                                           |

- Rows [03], [05], [06], and [10] leave cost, a broker outside the catalog, and a public status page unserved, each a category of `coverage.md` section 04.1 of its own (rows [17], [28], and none)
- On `local` each of the ten reads the same dashboards and rules as its production, since section 03.1 changes lifetimes and bounds alone, and an `above` row of the Ledger or the Marketplace fires in vmalert on a developer's computer, its `for` window counted from the session's start, before it reaches a pager
- Row [09]'s view across regions is served by `forms` naming one vendor stack for both environments, each process tagged with its environment; a self-hosted store shared by two environments is no form today, against decision [44]'s rule that two environments share no cluster

### [05.8]-[COST]

What the default costs the company with no money:
- Dollars: nothing a month; every member is free software, alerts use GitHub's notifications, and the outside probe runs on Cloudflare's free plan or inside the Free plan's Actions compute
- Sign-ups: none beyond the code host and DNS vendor accounts the definition already names
- Memory on its one machine, idle: about 380 to 430 MiB of working set (Collector 57 to 126, VictoriaMetrics 50, VictoriaLogs 16, VictoriaTraces 15, Grafana 222), and about 715 MiB of `VmRSS`, with the contrib Collector; the `ocb` Collector takes about 30 MiB of that off [L3]; under the load of section 04.3 the stores and Collector add about 200 MiB
- Memory on a developer's computer under `local`: about 140 MiB of working set and 131 of `anon` in its guest after an hour of a dev load, against about 389 for the draft's five containers, Grafana adding about 200 while it runs (section 03.1, [L9])
- Memory against the next form: ClickHouse alone idles at 721 MiB and ClickStack at 1.32 GiB before any app runs, and Grafana's own four stores with Grafana at 1.18 GiB

What the same company pays grown:
- On its own machine for telemetry, the cost of that machine, and nothing more
- On Grafana Cloud, nothing while it stays under 10,000 series and 50 GB a month of logs and of traces with 3 users, then $19 a month and $6.50 per 1,000 series beyond
- On Honeycomb, Datadog, Axiom, or Dash0, each vendor's price of section 04.4, and one vendor module of this product per vendor

### [05.9]-[OPEN]

Each question that stays open, with the one run or the one owner's choice that closes it:

| [INDEX] | [QUESTION]                                                                                                       | [CLOSED_BY]                                                                                                                                                                                 |
| :-----: | :--------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
|  [01]   | Whether alert issues land in the definition's repository or a repository of their own                            | The owner: a public repository makes its alerts public, and a private one costs a minute of compute per alert                                                                               |
|  [02]   | Which credential Grafana and the outside probe hold to dispatch the workflow                                     | The owner: a fine-grained token with Actions write on the one repository, made once by a person, or a GitHub App the account installs, whose hour-long installation token the engine renews |
|  [03]   | Whether a Rust app gets OBI, privileged, for spans with no code                                                  | Trial [U9]: OBI v1.0.0 beside a Rust app using `rustls`, reading its spans back                                                                                                             |
|  [04]   | Thresholds of section 05.3 per process                                                                           | A field of a process row once a consumer asks, held against the ten companies                                                                                                               |
|  [05]   | How `exec` keeps Node's layer to the app's process, since `NODE_OPTIONS` reaches `npm` and its children as `api` | A run of `exec api -- npm run dev` and `npm test` under a guard that starts the SDK in the process `entry` or a dev server names, read back per process                                     |
|  [06]   | One rule evaluator for every environment                                                                         | Trial [U14]                                                                                                                                                                                 |

## [06]-[DRAFTED_ROWS]

Rows in the form of `DESIGN.md` section 16, for the directing session:

> | [new-1] | Telemetry is a category every environment holds with no row, `local` included in the form of decision [new-15]: one Collector on each machine and one telemetry instance on the environment's `on` machine, of VictoriaMetrics, VictoriaLogs, VictoriaTraces, and Grafana on a Docker network of their own that the Collector and Grafana alone join, placed elsewhere by `instance(telemetry, <name>, { on, retention })`; replaces row [11] of `DESIGN.md` section 06.1 and its lines 250 to 252, and amends decisions [31] and [216] | One store per signal bounds each signal's disk by its own flag and idled at 14 to 81 MiB for three, where ClickHouse idled at 721 MiB and ClickStack at 1,352, and an app on the project's network could delete metric series (`research/observation.md` section 04.3, [R5]) |

> | [new-2] | The engine sets in every app process and every container of an environment `OTEL_EXPORTER_OTLP_ENDPOINT` at its machine's Collector, `OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf`, `OTEL_LOGS_EXPORTER=none`, `OTEL_NODE_RESOURCE_DETECTORS=env,host,os,process` for `node`, `OTEL_SERVICE_NAME` as the app's name, and `OTEL_RESOURCE_ATTRIBUTES` holding `service.namespace`, `deployment.environment.name`, `zirbana.process`, and `service.version`, and a container's `env` stating an `OTEL_` name replaces the engine's for that container; amends decision [45] and `DESIGN:202` | No SDK of four reads another name or a prefix, two default to gRPC where every store takes HTTP, and Node's SDK exports logs its app also writes to standard output (`research/observation.md` section 05.1) |

> | [new-3] | Each container's log driver is `json-file` with `max-size` and `max-file` from its limits, `tag` its name, and `labels` naming its `zirbana.*` labels, and each machine's Collector reads `/var/lib/docker/containers` through `file_log`'s `container` operator with `add_metadata_from_filepath: false`, its own container excluded by `${env:HOSTNAME}`, only containers labelled with its backend kept, and offsets in `file_storage`, as it reads `/var/log/pods` under a cluster; replaces the `local` driver of decision [211] and `DESIGN:699-700` | `local` files are protobuf only Docker reads, the `fluentd` driver held an outage's 100,000 lines in `dockerd`'s memory (176 to 350 MiB) where `json-file` delivered all of them with `dockerd` growing 1.5 MiB, and the operator's defaults on Docker's paths failed every entry and fed their errors back (`research/observation.md` [R1], [R2], [L7]) |

> | [new-4] | Each catalog member states its telemetry: PostgreSQL a role with `pg_monitor` read by the `postgresql` receiver, PgBouncer a `stats_users` entry read by `pgbouncer_exporter`, Valkey an ACL user allowed `info` alone read by the `redis` receiver, SeaweedFS `-metricsPort` scraped by `prometheus`, and Traefik OTLP metrics and traces to its machine's Collector; amends decisions [265] and [454] | No member but Traefik exposes OTLP, and each receiver is the contrib component for that protocol (`research/observation.md` section 04.2) |

> | [new-5] | The Collector is a distribution the catalog builds with `ocb` from a manifest of the components section 05.2 names, published as an image and pinned by digest, one container per machine with the host's root read-only, Docker's socket, and the host's `journalctl` run through `root_path`, reached by apps over the environment's Docker network on 4318 and publishing no host port, and a DaemonSet under `scheduling: 'cluster'` | The contrib image read the guest's journal through the host's `journalctl`, and the built distribution idled at 37 MiB of anonymous memory against contrib's 68 on one configuration (`research/observation.md` [R3], [L3]) |

> | [new-6] | The base copies the OpenTelemetry Operator's auto-instrumentation layer for `node`, `python`, and `dotnet` into each image and sets its variables, `--import` of `import-in-the-middle`'s `register-hooks.mjs` before the layer's `register.mjs` for Node, Python's packages resolved per app against its lockfile with only `sitecustomize` ahead of site-packages, and leaves it out where the app's lockfile names that language's SDK; under `exec` of `local` the engine keeps each layer for this computer's platform in its own folder and sets the same variables | Zero-code packages exist for those three and none for Rust, the Operator's images are the published form of each layer, Node's Linux layer ran on macOS unchanged, and Python's prepended layer replaced an app's pinned `requests`, `urllib3`, and `protobuf` (`research/observation.md` section 05.1, [L6]) |

> | [new-7] | Each environment's Grafana reads files the engine writes under `/etc/grafana/provisioning`: three datasources, one dashboard per environment, app, part member, and machine, and the alert rules of `research/observation.md` section 05.3, with unused bundled datasource plugins disabled and the VictoriaLogs plugin baked into its pinned image | Provisioning holds every resource as a file, and disabling unused plugins took Grafana from 534 to 222 MiB idle (`research/observation.md` [T5]) |

> | [new-8] | `alerts` of an environment lists destinations, `mail(address)`, `webhook(url)`, or a vendor module's value; with none, each alert reaches the definition's repository as a `workflow_dispatch` of the generated workflow file, whose job `zirbana alert` opens, assigns to the account's people, comments on, and closes one issue per alert fingerprint, under a fine-grained token holding Actions write alone; amends decision [24] | GitHub mails assignees and watchers and pushes assignments to phones with no sign-up, `workflow_dispatch` needs no Contents write, and Grafana's webhook takes a payload template and a bearer (`grafana/alerting@71374176ca7b:receivers/webhook/v1/config.go#L59-L69`) |

> | [new-9] | Every route is probed from every machine's Collector every 30 s, and from outside by the uptime category's hosted form, resolved to the account's DNS vendor where it runs scheduled code (Cloudflare Workers) and to the code host's schedule otherwise, each reporting through decision [new-8]'s path | A probe on the machine it watches cannot report that machine down, and Cloudflare's free plan runs a trigger every minute (`research/observation.md` section 05.3) |

> | [new-10] | Error tracking is the contrib `exceptions` connector turning every recorded exception, span event or log record, into one log record and a counter by service and `exception.type`, with a dashboard of types and an alert per new type whose issue carries the stack; no Sentry protocol enters | No SDK implements exceptions as log records yet, Sentry self-hosted needs 7,000 MB at its smallest, and GlitchTip makes no issue of an OTLP record (`research/observation.md` section 05.3) |

> | [new-11] | An app's `alerts` lists `above(<instrument>, <value>, { for })` and `below(...)` rows naming OpenTelemetry instruments its code emits, every derived and stated rule is over metrics, and the engine sets each store's OTLP metric naming to one Prometheus form, `-opentelemetry.usePrometheusNaming` on VictoriaMetrics, so one PromQL rule reads every metric store | VictoriaMetrics and Mimir name one OTLP metric differently by default ([R4]), and log and trace query languages differ per vendor |

> | [new-12] | The engine exports its own spans of each command through `tracing-opentelemetry` over `opentelemetry-otlp` with `http-proto` and `hyper-client`, and one log record per `apply`, release, and sweep, to the environment's Collector through the forward each act already holds | That tree holds no `tonic`, `reqwest`, `time`, or `chrono` (`research/observation.md` section 05.1) |

> | [new-13] | `zirbana connect telemetry` forwards to the environment's Grafana, starting it on `local` under decision [new-15], and prints its address, and `zirbana logs <name>` reads VictoriaLogs for every name but the telemetry instance and Collector, which it reads from Docker; amends phase [07] slice S16 | Grafana publishes no host port, and a store holds every replica and machine where Docker holds one container's cache |

> | [new-14] | Each store's bound is set from the instance's `retention` (30 days by default) and its machine's disk: `-retentionPeriod` on all three, `-retention.maxDiskUsagePercent` on VictoriaLogs and VictoriaTraces, and `-storage.minFreeDiskSpaceBytes` on VictoriaMetrics at a tenth of the disk | VictoriaMetrics single-node holds no byte cap and its floor stops writes, and a share of the disk yields as PostgreSQL grows beside it (`VictoriaLogs@v1.54.0:app/vlstorage/main.go#L39`) |

> | [new-15] | On `local` the Collector and the three stores are development parts of the session, started by `up` or `exec` beside its parts and removed at session end with their volumes kept, each under a memory limit, with 7 days of retention and 1 GiB on VictoriaLogs and VictoriaTraces, and vmalert evaluates every rule there, notifying nobody; Grafana is `expiring('1h', { renew: 'activity' })`, started by `connect telemetry` or an MCP read that needs it, its image pulled at that first start; amends row [06] of `DESIGN.md` section 11's lifetimes (`DESIGN:1034`) | The session form held 140 MiB of working set after an hour against 357 idle for five containers, Grafana alone taking 198, a Grafana rule's `for` counts only Grafana's own evaluations (`grafana@v13.3.2:docs/sources/alerting/fundamentals/alert-rule-evaluation/_index.md#L79`), and Grafana answered 0.94 s after a start on its kept volume (`research/observation.md` section 03.1, [L1] to [L5]) |

> | [new-16] | `exec` holds its process's standard output and error as two pipes and leaves its input on the terminal, writes each line unchanged to its own output or error, and exports each as one log record with that process's resource attributes and its stream to the Collector of its environment, and sets `OTEL_EXPORTER_OTLP_ENDPOINT` at the port that Collector publishes on `127.0.0.1`; amends decision [473] | A process under `exec` writes to a terminal no Collector reads, the guest mounts nothing of this computer, and a pseudo-terminal merged both streams and echoed typed input into the log (`DESIGN:508`, `research/observation.md` section 03.1) |

Rows of `DESIGN.md` and `SHAPE.md` these change:
- `DESIGN:239` row [11] of section 06.1 becomes `Telemetry | Environment | VictoriaMetrics, VictoriaLogs, VictoriaTraces, Grafana | ClickHouse | Endpoint per machine | Server or vendor`, and `DESIGN:250-252` say ClickHouse is analytical alone and telemetry is one store per signal
- `DESIGN:202` gains one line: telemetry variables are OpenTelemetry's own names, which the engine sets
- `DESIGN:699-700` and decision [211] take the `json-file` driver of [new-3], and decision [216]'s one network per project gains the telemetry instance's network of its own
- `DESIGN:1006` stands: the telemetry endpoint is derived and no row states it
- `DESIGN:1262` decision [31] loses "telemetry stores in ClickHouse, outside the first build"
- `DESIGN:1685` decision [454] loses "SeaweedFS's metrics port stays off until the telemetry category", and decision [265]'s flags gain `-metricsPort`
- `SHAPE:129-145` gains rows `alerts` (destinations, none: the repository's issues) and keeps `instances` taking `telemetry`
- `SHAPE:150` names `telemetry` beside `postgres` and `cache` as a builder `instance` takes
- `SHAPE:185` app fields gain `alerts`, and `SHAPE:437` section 05.1 gains a line that every process also receives OpenTelemetry's own variables
- `SHAPE:393` `connect` names telemetry among the parts it opens a client on
- `SHAPE:403` and `SHAPE:405` gain that `exec` exports its process's output and `up` starts the telemetry instance of `local` with its parts, Grafana excepted
- `DESIGN:1034` row [06] of section 11 names the telemetry instance among development parts, and decision [473] gains decision [new-16]'s output path

Landed code these change, read at `HEAD`:
- `crates/planner/src/docker.rs:119` writes `HostConfigLogConfig { typ: Some("local") }` for every container, which [new-3] replaces with `json-file` and its options, and its plan tests with it
- `crates/catalog/src/object_storage/seaweedfs.rs:19` flags gain `-metricsPort` under [new-4]
- No code reads or writes an `OTEL_` name today, so [new-2] adds to the plan of each container and of `exec`
- No `exec` command exists at `HEAD` (`crates/cli/src/commands/` holds `apply`, `emit`, `plan`, `session`, and `tend`), so [new-16] enters with it in phase [06], and the session process of `commands/session.rs` removes the telemetry containers by their session label as it removes parts

## [07]-[PHASE]

Decision [71] builds observation with the first machine, so it enters as a phase of its own beside phase [07], `[O1]` to `[O3]` in `STANDARD.md` section 06, with slices in the order they can be built:

| [INDEX] | [SLICE]               | [BUILDS]                                                                                                                    | [WAITS_ON]                                 |
| :-----: | :-------------------- | :-------------------------------------------------------------------------------------------------------------------------- | :----------------------------------------- |
|  [01]   | O1 variables and logs | [new-2] in each container's plan and in `exec`, [new-3] in `planner/src/docker.rs`, [new-16] in `exec`, under `local` first | Phase [06] `exec`                          |
|  [02]   | O1 Collector          | [new-5]: the `ocb` manifest, its published image, and the configuration renderer per machine and for `local`                | Nothing                                    |
|  [03]   | O1 stores             | [new-1], [new-14], and [new-15] as one catalog member with its forms on `local` and a machine                               | The member interface of phase [04]         |
|  [04]   | O2 parts              | [new-4] per member: roles and users through the share procedure, flags, Traefik's OTLP                                      | Phase [06] S5 to S8, and [U8]              |
|  [05]   | O2 Grafana            | [new-7]: datasources, then dashboards and rules derived per kind                                                            | O1 stores                                  |
|  [06]   | O2 zero-code          | [new-6] in each base, and each layer for this computer under `exec`                                                         | Phase [07] S7 to S9                        |
|  [07]   | O2 engine's spans     | [new-12], with ledger rows for `opentelemetry-otlp` and `tracing-opentelemetry`                                             | O1 Collector                               |
|  [08]   | O3 alerts             | [new-8] and [new-11], with the workflow's trigger                                                                           | O2 Grafana, phase [08], [U6], and [U14]    |
|  [09]   | O3 probes and errors  | [new-9] and [new-10]                                                                                                        | Phase [07] S12 routes, O3 alerts, and [U7] |
|  [10]   | O3 reading            | [new-13]: `connect telemetry`, `logs` from the store, then MCP tools in phase [09]                                          | O1 stores, phase [07] S16                  |
|  [11]   | Hosted form           | `grafana.cloud` first, in phase [10] with the other hosted forms                                                            | O2 Grafana                                 |

- O1 runs beside phase [07]'s early slices, O2 lands before phase [07] closes, so the first app on a machine reports, and O3 follows phase [08]'s workflow
- Tests are golden documents of each renderer (Collector configuration, Grafana files, `OTEL_*` per process) and live cases on Docker that send a span, a log line, and a metric through the Collector and read each back from its store

## [08]-[SECOND_ROUND]

A fresh agent read the draft as naive and returned ten faults, each with a source or a run; each is landed or refused here:

| [INDEX] | [FAULT]                                                                                                              | [LANDED]                                                                                   |
| :-----: | :------------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------- |
|  [01]   | The `fluentd` driver holds an outage's lines in `dockerd`'s memory, which no container limit bounds [R1]             | Landed: `json-file` read by `file_log`, one form with the cluster's [R2]; [new-3] replaced |
|  [02]   | No zero-code layer writes exceptions as log records, so a LogsQL grouping sees nothing                               | Landed: the `exceptions` connector to a counter and a record; [new-10] replaced            |
|  [03]   | Dashboards and rules do not carry to Grafana Cloud as written: metric naming and log and trace languages differ [R4] | Landed: every rule over metrics, one naming set on each store; [new-11] amended            |
|  [04]   | `repository_dispatch` needs Contents write, and GitHub Mobile does not push a watched repository's issues            | Landed: `workflow_dispatch` under Actions write, issues assigned; [new-8] amended          |
|  [05]   | Apps on the project's one network reach Grafana as Editor and can delete metric series [R5]                          | Landed: a network of its own and `-deleteAuthKey`; [new-1] amended                         |
|  [06]   | No Collector component caps one app's rate, against section 05.6 row [05]                                            | Landed: the row now names the per-container log cap and states no other bound              |
|  [07]   | The host's `journalctl` serves the contrib image, so no base of its own is needed [R3]                               | Landed: the contrib image pinned; [new-5] replaced and [U1] closed                         |
|  [08]   | Node's SDK and Pino send each log line twice, by OTLP and by standard output                                         | Landed: `OTEL_LOGS_EXPORTER=none`, container output as the one log path; [new-2] amended   |
|  [09]   | A byte cap does not yield as PostgreSQL grows on the same disk                                                       | Landed: `-retention.maxDiskUsagePercent`; [new-14] amended                                 |
|  [10]   | Collector core v0.166.0 was released 2026-11-24, not 2026-11-23, and its contrib image is still unpublished          | Landed in section 04.1 and [U2]                                                            |

- What changed in the form: the log path, the error path, where the stores sit on the network, the Collector's image, the credential and event of the alert path, and the bound of logs, metrics naming, and disk
- What stood under attack: the Collector per machine, the three Victoria stores with Grafana, `OTEL_*` outside the prefix, the zero-code layers, the outside probe, the analytical answer, and the delivery of every line through `fluentd` once memory allowed it
- The first round also ran [T12] to [T14] after the draft, closing Node 26, Python 3.15, and .NET 11 for the zero-code layers

A third round on 2026-11-24 settled `local`: the draft gave it the five containers of a machine, and its own answer, the session form of section 03.1, went to a fresh agent told nothing of its reasons, which returned eight faults, each landed here:

| [INDEX] | [FAULT]                                                                                                        | [LANDED]                                                                        |
| :-----: | :------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------ |
|  [01]   | Python's prepended layer replaced an app's pinned `requests`, `urllib3`, and `protobuf`, in every environment  | Landed: resolved per app against its lockfile; [new-6] amended, [U11] replaced  |
|  [02]   | `register.mjs` registers no hook, and the loader forms warn on Node 26                                         | Landed: `import-in-the-middle`'s `registerHooks` form; [new-6] amended          |
|  [03]   | `NODE_OPTIONS` under `exec` instruments `npm` and its children as the app, and probes a cloud metadata address | Landed in part: resource detectors in [new-2]; the guard is open row [05]       |
|  [04]   | Grafana started on demand counts a `for` window from its own start, so `local` rules could not fire            | Landed: vmalert in the session; one evaluator everywhere is [U14]               |
|  [05]   | A pseudo-terminal merged output and error, ended lines in CRLF, and logged typed input                         | Landed: two pipes, input left on the terminal; [new-16] amended, [U13] replaced |
|  [06]   | `docker_stats` and `file_log` select no container by label, and the manifest held no `filter` processor        | Landed: a `filter` processor per backend; section 03.1 and [new-3] amended      |
|  [07]   | "About 100 MiB" was a two-minute reading, 158 MiB after 26 minutes                                             | Landed: [L9]'s hour replaces it                                                 |
|  [08]   | Guest working set is not what the Mac pays: a freed tmpfs left the VM processes' RSS where it was              | Landed: cost restated against the guest, [U12] closed by the run                |

- Smaller faults landed: Grafana's stop takes the `expiring` lifetime with `renew: 'activity'` of `SHAPE:294` where it named no mechanism, the VictoriaLogs plugin is part of Grafana's image where section 03.1 counted it apart, and a pull of Grafana at the first `up` was refused, since its unpack fills page cache the Mac keeps
- What stood under attack: a host process reached the guest's published Collector 0.14 s after `docker run` in 4 of 4 runs, Grafana answered 0.84 s to 2.01 s after start, the `ocb` and contrib Collectors held 40 and 75 MiB, the Node layer holds no native file, and the macOS asset of the .NET layer exists
- What changed in the form: the session's rule evaluator, the `exec` output path, Python's layer in every environment, and Node's hook form; what stood: the same members on `local`, Grafana on demand, the `ocb` distribution, and no row in any environment

## [09]-[UNVERIFIED]

- Unverified [U2]: GHCR held contrib's per-platform tag `0.166.0-arm64` at 03:35 UTC on 2026-11-25, which [L1] to [L4] ran, and answered `MANIFEST_UNKNOWN` for the index tag `0.166.0`; a `crane digest` of the index tag settles it
- Unverified [U6]: Grafana's webhook `payload.template` writes the body `workflow_dispatch` requires, `{"ref", "inputs"}`, and the job finds its issue by fingerprint; one alert against a scratch repository the owner names settles it
- Unverified [U7]: a Cloudflare Worker's cron trigger probes a route every minute and posts a `workflow_dispatch`; it needs the owner's Cloudflare account
- Unverified [U8]: `pgbouncer_exporter` v0.12.1 reads PgBouncer 1.26.1 under a `stats_users` entry; one run beside the member's image settles it
- Unverified [U9]: OBI v1.0.0 captures spans of a Rust app whose TLS is `rustls`, which its documents do not name
- Unverified: VictoriaLogs' and VictoriaTraces' cluster modes at v1.54.0 and v0.13.0, whose `-help` names `-storageNode` and flags that work "only for cluster setup"; their `docs/` at those tags settle what a cluster form runs
- Unverified: the header names of SigNoz Cloud's and ClickHouse Cloud Observability's OTLP endpoints, which each workspace's console shows
- Unverified: Datadog's free plan, absent from its pricing page; its plan page settles it
- Unverified: Honeycomb's free retention, "60 days for most customers" on its data protection page
- Unverified: the `redis` receiver's tests run Redis 6.0.3 and 8.2.1 alone, and the `postgresql` receiver's 13.18 and 17.2 alone; [T11] ran each against this product's images
- Unverified [U10]: .NET under `exec` on a Mac with `opentelemetry-dotnet-instrumentation-macos.zip` of v1.20.0 and the variables of section 05.1; one `dotnet new web` run on this computer with those variables, its span read back, settles it
- Unverified [U11]: Python's layer resolved against an app's lockfile with `uv` for that app's Python, and placed after its site-packages but for `sitecustomize`, keeps the app's pins and still instruments it; one run of the second round's pinned app under that form settles it
- Tried, not owed: Lima v2.3.0 attaches a traditional balloon device (`lima-vm/lima@v2.3.0:pkg/driver/vz/vm_darwin.go#L916-L922`), a code search of its default branch found no call setting the balloon's target, and a freed 600 MiB tmpfs left the VM processes' RSS within 60 MiB (second round), so memory a guest touched stays with it
- Unverified [U13]: `exec -- bash` and a Node or Python REPL stay usable with input on the terminal and output on pipes, and `INT` still reaches both processes under decision [473]; one `exec` of each settles it
- Unverified [U14]: one rule evaluator in every environment: vmalert v1.157.0 over the rule files of [new-11] with Grafana or Alertmanager v0.35.1 routing on machines, against Grafana evaluating there; until a run shows vmalert's `-notifier.url` reaching a router that writes the body `workflow_dispatch` requires, machines evaluate in Grafana and `local` in vmalert, two evaluators of one rule set that the owner's rule refuses, so slice O3 alerts waits on it
