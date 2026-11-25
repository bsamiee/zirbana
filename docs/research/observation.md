# [OBSERVATION]

Design of observation as one form for a company built from nothing: what collects, stores, shows, and alerts on every app, part, machine, and act of the engine with no row a consumer writes, fourth round. It rebuilds the third round's draft against its second round by another runner (`behind/second-round-observation.md`, `overturn` on placement, collection, metric identity, rule evaluation, and notification), the observation faults of the whole definition's second round (`behind/second-round-shape-whole.md` F10), `behind/product.md` F15, and the forms `shape-whole.md` settled on 2026-11-25 (`network` and `forms` on the backend, `place` as the one placement word, one evaluator, the relay and a GitHub App opening issues). Specs were read at `BASE` `01a8f6b` on 2026-11-25 through `git show`; `growth.md`, `delivery.md`, and `work-model.md` held uncommitted rewrites in the checkout that day, read where this file cites them and named as such. Sources were read that day at the newest release of each project (none newer than the third round's), in source at its tag where code decides a fact, and the binaries' own `-help` where a flag decides one. Trials ran that day on this Mac's Colima guest (Docker 29.5.2, Ubuntu 24.04.4, kernel 6.8, 4 CPUs, 5.77 GiB) in containers named `zirbana-trial-design-observation-3-*`, each removed after, with scripts, configurations, and logs under `<scratchpad>/agents/design-observation-3/trial/`. Earlier rounds' trials keep their labels and their numbers in section 04.3. Rows of section 06 use `[new-N]`, and this file decides nothing. The owner removed one machine vendor from the product on 2026-11-25, so a machine is written `<vendor>.server(...)` throughout.

Citations take these forms:
- `FILE:line` cites a spec at `BASE`, where `SHAPE`, `DESIGN`, `BRIEF`, `ARCH`, and `STANDARD` are the files of `docs`
- `<repo>@<tag>:<path>#L<n>` cites a file of a GitHub repository at a tag, and `-help` cites a binary's own flag text at the release named
- `[Tn]`, `[Rn]`, and `[Ln]` name trials of the first three rounds, `[Vn]` one of this round, all in section 04.3, and `[Un]` one still owed, in section 05.10
- `F<n>` names a fault of `behind/second-round-observation.md`, and `SW-F<n>` one of `behind/second-round-shape-whole.md`

## [01]-[TOPIC]

A company built from nothing learns that something broke from a customer unless every app, part, machine, and change reports to one place that keeps it, draws it, and wakes a person: all ten companies of `coverage.md` section 02 meet logs, metrics, dashboards with alerts, uptime checks, and error tracking in their first year, and seven of them traces and a collector. Today each of those is a file a team writes (Collector YAML, dashboard JSON, alert rules, a probe list, an SDK key per app), 39 files in the OpenTelemetry demo alone (`coverage.md` section 03). In this product observation is a category every environment holds with no row: the engine writes both ends of every join, so every process, part, and machine reports into one Collector on its machine; one evaluator reads one rule set over metrics in every environment; dashboards and rules are derived from what the definition states; an app states only conditions on its own instruments; and a grown company moves the stores to their own machine or to a vendor by one environment value, with no app row, app code, or test changed.

## [02]-[CONSUMER_WRITES]

The company with no money writes nothing for observation. Its definition, in the form of `shape-whole.md` section 02.1, holds no telemetry line:

```typescript
// backend.ts
import { backend, environment, identity, machine, route } from 'zirbana';
import { cloudflare } from 'zirbana/cloudflare';
import { resend } from 'zirbana/resend';
import { tailscale } from 'zirbana/tailscale';
import { <vendor> } from 'zirbana/<vendor>';
import { api } from './apps/api/app.ts';
import { web } from './apps/web/app.ts';

export default backend('tally', {
    network: tailscale.tailnet(),
    forms: [cloudflare.r2(), resend.mail()],
    apps: [web, api],
    environments: [
        environment('production', {
            zone: cloudflare.zone('tally.example'),
            machines: [machine('one', <vendor>.server({ size: '<plan>', region: '<region>' }))],
            routes: [route(web.processes.web), route(api.processes.web, { subdomain: 'api' }), route(identity, { subdomain: 'auth' })],
        }),
    ],
});
```

An app that wants an alert on an instrument its own code emits states it in its own row, by the instrument's OpenTelemetry name and a typed condition, never in a store's query language:

```typescript
// apps/api/app.ts
import { alert, app, count, current, percentile, postgres, python, ratio } from 'zirbana';

export const api = app('api', python('./apps/api'), {
    needs: { db: postgres({ structure: './sql' }) },
    processes: { web: { entry: ['api/main.py'], port: 8000 }, work: { entry: ['api/work.py'] } },
    alerts: {
        paymentsFailing: alert([count('payments.attempts', { where: { outcome: 'failed' }, over: '30m', above: 5 }),
                                ratio('payments.attempts', { where: { outcome: 'failed' }, over: '30m', above: 0.2 })],
                               { by: ['payment.method'], severity: 'page' }),
        unsettled: alert(current('ledger.unsettled', { above: 0, for: '30m' })),
        slowCheckout: alert(percentile('checkout.duration', 0.99, { over: '10m', above: '2s' })),
    },
});
```

The same company at fifty people, with a machine of its own for telemetry and a pager, then with a vendor's hosted form:

```typescript
// environments/production.ts, the rows observation adds
import { environment, machine, place, telemetry } from 'zirbana';
import { grafana } from 'zirbana/grafana';
import { pagerduty } from 'zirbana/pagerduty';

const watch = machine('watch', <vendor>.server({ size: '<plan>', region: '<region>' }));

export const production = environment('production', {
    // zone, routes, and machines as before, with `watch` added to machines
    place: [place(telemetry, { on: watch })],
    oncall: [pagerduty.service('<service>')],
});

// the same environment on a vendor's form, replacing the place row
export const productionHosted = environment('production', {
    forms: [grafana.cloud()],
    oncall: [pagerduty.service('<service>')],
});
```

What differs between the two companies:
- Rows added are environment rows alone: `place(telemetry, { on })` puts the stores on a machine of their own, `oncall` names who is woken for an alert of severity `page`, and `forms: [grafana.cloud()]` takes a vendor's stores and viewer
- No app row, app code, or test changes between them: every process keeps the same `OTEL_*` variables pointing at its own machine's Collector, `alerts` of `api` stay as written, and only the Collector's exporter and the read plane's form change
- `telemetry` is an import of the declaring package passed uncalled to `place`, as `postgres` is (`shape-whole.md` row [new-4]), since the category has no request under `needs` and its one instance per environment takes no name
- No `retention` field exists: logs and traces keep what their share of the disk holds, metrics keep the days their share holds at the rate the last apply measured, the plan prints each (section 03 join [15]), and a company that needs longer history gives telemetry a larger disk or a machine of its own
- `alerts` of an app are conditions, and `oncall` of an environment are destinations, two concepts under two words where the third round's draft wrote `alerts` for both (second round section 2)
- With no `oncall` row every alert opens, comments on, and closes one issue in the definition's repository, assigned to its people, which GitHub mails to each assignee and pushes to an assignee's phone; `oncall` adds a page beside the issue for severity `page` alone

On `local` the definition holds no telemetry line either, and a developer reads a log line, a trace, a metric, and the state of every rule of their app with commands they already type:

```bash
zirbana up                          # parts, the Collector, three stores, and vmalert start; Grafana does not
zirbana exec api -- uv run api      # each output line prints here as before and enters the log store
zirbana logs api --follow           # the same lines from the store, every process of `api` merged
zirbana connect telemetry           # starts Grafana, opens http://127.0.0.1:<port> at the `api` dashboard
```

When the same backend runs on a machine:
- `backend.ts` gains the machine and environment rows that growth already adds, and holds no telemetry line in either
- `apps/api/app.ts`, the app's code, its tests, and its `alerts` stay as they are
- `logs` and `connect telemetry` read the same names, dashboards, and rules, naming that environment
- `OTEL_*` values differ, and the engine writes them in both places

## [03]-[ENGINE]

From those lines the engine runs, in every environment with machines, one Collector on each machine and one telemetry instance on the machine the environment's placement records for it: VictoriaMetrics, VictoriaLogs, VictoriaTraces, vmalert, and Alertmanager, on a filesystem of fixed size, with Grafana started on demand. `local` holds the same members at the grain of a session (section 03.1). Each join between two services that must agree is written from one statement:

| [INDEX] | [JOIN]                            | [STATED_BY]                          | [ENGINE_WRITES]                                                                                                                                                                                                                                                                                                                                                                             |
| :-----: | :-------------------------------- | :----------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
|  [01]   | Collector and every app exporter  | Nothing                              | `OTEL_EXPORTER_OTLP_ENDPOINT` at its machine's Collector on 4318, `OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf`, `OTEL_LOGS_EXPORTER=none`, the span limits of section 05.1, and log correlation (`OTEL_PYTHON_LOG_CORRELATION=true`, Node's logger instrumentations), in every process container and under `exec`                                                                            |
|  [02]   | One process across three signals  | The backend's, app's, process's name | `OTEL_SERVICE_NAME=<app>` and `OTEL_RESOURCE_ATTRIBUTES` holding `service.namespace=<backend>`, `deployment.environment.name`, `service.instance.id` as the container's own name (`<app>.<process>.<replica>`, the pod's name under a cluster), `service.version` as the release, unpromoted, `zirbana.process`, and `zirbana.copy` in a preview copy (`pr-<n>`); the same keys on its logs |
|  [03]   | Identity and every metric store   | Nothing                              | One promotion list, `service.name`, `service.namespace`, `service.instance.id`, `deployment.environment.name`, `zirbana.process`, `zirbana.copy`, set on VictoriaMetrics by `-opentelemetry.promoteResourceAttributes` and on a hosted store by its own setting, with Prometheus naming and suffixes on both                                                                                |
|  [04]   | Container output and the pipeline | Nothing                              | Docker's `json-file` driver with `max-size` and `max-file` from the container's limits, `tag`, and `labels`, read by `file_log`'s `container` operator with `retry_on_failure` on and offsets in `file_storage`, a JSON line's `trace_id` and `span_id` parsed onto its record; the one log path of every process and part                                                                  |
|  [05]   | Collector and its store           | The placement of `telemetry`         | One `otlp_http` exporter per signal with a persistent sending queue in `file_storage`, retrying with no deadline, to the stores by their CoreDNS names over the tailnet, with each store's basic-auth credential from the secret store, or to the vendor's endpoint with its credential                                                                                                     |
|  [06]   | Zero-code instrumentation         | The app's base                       | The OpenTelemetry Operator's layer for `node`, `python`, and `dotnet` copied into the image with its variables, unless the lockfile already names an SDK                                                                                                                                                                                                                                    |
|  [07]   | Each part and its receiver        | The part's member                    | A monitoring role (`pg_monitor`) on PostgreSQL, an `info`-only ACL user on Valkey, `-metricsPort` on SeaweedFS, Traefik's OTLP metrics and traces, and the queue's own SQL read by `sql_query`                                                                                                                                                                                              |
|  [08]   | Machine and daemons               | The machine row and daemon rows      | `host_metrics` over the host's root, `docker_stats`, the journal through the host's `journalctl`, and the engine's `logs/<name>.log` files of decision [236]                                                                                                                                                                                                                                |
|  [09]   | Store and viewer                  | Nothing                              | Provisioned datasources: Prometheus type over VictoriaMetrics, the VictoriaLogs plugin, Jaeger over VictoriaTraces, each with its credential                                                                                                                                                                                                                                                |
|  [10]   | Definition and dashboards         | Apps, processes, routes, parts       | One dashboard per environment, app, part member, and machine, written as provisioned files, or through the vendor's HTTP API under a hosted form                                                                                                                                                                                                                                            |
|  [11]   | Definition and rules              | The same, and `alerts` of each app   | One rule file of typed conditions rendered to PromQL, read by vmalert over the environment's metric store, remote write and remote read set to that store so a restart keeps each rule's state                                                                                                                                                                                              |
|  [12]   | Rule and destination              | `oncall` of the environment          | Alertmanager with a kept volume, sending every alert to the relay, which opens, comments on, and closes one issue per alert group, sets a silence where a person closes one still firing, and answers the Watchdog's heartbeat; derived inhibitions; alerts of severity `page` to each `oncall` receiver as well                                                                            |
|  [13]   | Route and probe                   | Each route                           | An `http_check` target on every machine's Collector, and an outside probe at the zone's vendor or the code host, its interval derived from the account's limits                                                                                                                                                                                                                             |
|  [14]   | Exception and its group           | Nothing                              | A `transform` processor writing `exception.group`, a hash of service, type, and the top frame of app code, on every exception event; a `count` connector counting by type and group, kept cumulative by `delta_to_cumulative`, the group also written on the span; the relay fetching a representative record of a group into its issue                                                     |
|  [15]   | Telemetry and the machine's disk  | The machine's disk                   | A filesystem of fixed size for the instance, a loop file mounted by a systemd unit the engine writes, each store's share of it as `-retention.maxDiskSpaceUsageBytes` or a derived `-retentionPeriod`, and the Collectors' queues as their own bounded share                                                                                                                                |
|  [16]   | Engine's acts and the timeline    | Each `plan`, `apply`, release        | An operation record in the store before any change, exported as OTLP log records to the environment's Collector once one answers, each marked delivered, shown as annotations                                                                                                                                                                                                               |
|  [17]   | Read plane and the form           | `forms` of the environment           | One observation interface the CLI and the MCP read by name: logs with follow, a named panel as numbers, firing alerts, exception groups, slow traces, and retention left, each written per form in the store's own language                                                                                                                                                                 |

Placement and growth, each by a row already stated:
- Every machine's Collector reaches the stores by name over the tailnet (`shape-whole.md` row [new-2]), so a second machine joins with no row, and each store refuses a request with no credential, since the subnet a tailnet routes reaches every container of that machine (F2)
- Grafana and the stores share a Docker network of their own on the instance's machine that no app joins, and the stores also sit on the project's network for the Collectors, behind their credentials
- `place(telemetry, { on: watch })` is a move `shape-whole.md` row [new-5] derives: the Collectors' persistent queues hold their records, the stores stop, the engine copies their filesystem to `watch` over the tailnet, starts them there, and repoints every exporter, and the plan prints the copy's size and the hours the queues hold
- Under `scheduling: 'cluster'` the Collector is a DaemonSet reading `/var/log/pods` through the same `container` operator, which parses containerd's CRI lines there as it parses `json-file`'s on a machine (`pkg/stanza/operator/parser/container/parser.go#L109`), two formats one operator reads, the stores stay single servers each as a StatefulSet pinned to one node, and a cluster form of a store is a member choice of its own, never a consequence of scheduling (F2)
- Under a hosted form joins [05], [10], [11]'s datasource, and [17] address the vendor; vmalert and Alertmanager stay on the environment's machine, evaluating the same rule file over the vendor's Prometheus query endpoint with remote write to it; the self-hosted stores stay read-only until their data ages out
- Environments own their instances (`DESIGN:152`), so one view across regions is one hosted stack per residency cell, environments of one cell naming the same stack, since one stack for every region would break the cell's boundary (`shape-whole.md` section 02.4)

### [03.1]-[LOCAL]

`local` runs apps through `exec` on this computer with no image (`SHAPE:405`), its parts as development parts in the engine's guest, started by `up` or `exec` and removed at session end with their volumes kept (`DESIGN:1034` row [06]), and holds no machine row. Telemetry there is the same members with the same datasources, dashboards, and rules, each difference derived from what `local` is and none stated by a row:

| [INDEX] | [THING]           | [ON_A_MACHINE]                                  | [ON_LOCAL]                                                                        | [DERIVED_FROM]                   |
| :-----: | :---------------- | :---------------------------------------------- | :-------------------------------------------------------------------------------- | :------------------------------- |
|  [01]   | Collector, stores | Stable instance                                 | Development parts of the session, started beside the parts in parallel            | Lifetime of every part of local  |
|  [02]   | Grafana           | `expiring('1h', { renew: 'activity' })`         | The same, from `connect telemetry` or an MCP read that needs it                   | Nobody reads it unasked          |
|  [03]   | Grafana's image   | Pulled at its first start                       | Pulled at its first start, the VictoriaLogs plugin baked in                       | Unpacking fills guest page cache |
|  [04]   | Receivers         | Every one of section 04.2                       | `otlp`, `file_log`, `docker_stats`, and the parts' own                            | No machine row, no zoned route   |
|  [05]   | Disk              | A share of the machine's disk, at least 4 GiB   | A filesystem of 1 GiB in the guest                                                | A laptop's disk                  |
|  [06]   | Rules             | vmalert, Alertmanager to the relay and `oncall` | vmalert over the same rule file, notifying nobody; the CLI and MCP read its state | No issue opens from a laptop     |
|  [07]   | Machine dashboard | One per machine                                 | None                                                                              | No machine row                   |

Three joins take another form on `local`, each from where an `exec` process runs:
- Join [01]: `OTEL_EXPORTER_OTLP_ENDPOINT` is `http://127.0.0.1:<port>`, a free port the engine picks and publishes from the Collector, which the guest forwards to this computer; a Node and a Python process on macOS reached the guest's Collector that way [L6]
- Join [04]: `exec` holds the process's standard output and error as two raw pseudo-terminals, one each with output processing off, copying this terminal's window size and forwarding `SIGWINCH`, leaves its input on the terminal, writes each line to its own output or error unchanged, and exports it as one OTLP log record with the process's resource attributes and its stream, through `opentelemetry-proto` 0.33.1's log messages encoded by `prost` and posted by `hyper` (section 05.1), since the guest mounts nothing of this computer (`DESIGN:508`) and a file there reaches no Collector
- Join [06]: with no image, `exec` sets the variables the image's base sets and points them at layers kept in the engine's folder: Node's Linux layer is plain JavaScript and ran on macOS unchanged, `OTEL_NODE_RESOURCE_DETECTORS=env,host,os,process` keeping it from probing a cloud's metadata address, Python's is resolved per app (section 05.1), and .NET takes `opentelemetry-dotnet-instrumentation-macos.zip` of the same release [L6]

A container of `local` takes `json-file` read by `file_log` as on a machine, and each backend's Collector keeps only records of containers labelled with its backend through a `filter` processor, since two backends' sessions share the guest and neither `file_log` nor `docker_stats` v0.166.0 selects containers by label (`receiver/dockerstatsreceiver/config.go#L31-L45` holds `excluded_images` alone). Two raw pseudo-terminals keep the stream apart and lines in LF, no keystroke enters a record, and a program that checks its output for a terminal keeps its colors and progress bars, where one pseudo-terminal for all three streams merged output and error, ended lines in CRLF, and echoed typed input, and pipes cost every program its terminal (second round, trial C); the exported record has ANSI escapes removed.

What the forms cost on the guest in MiB of working set, `anon`, and `VmRSS`, idle after 90 s where a row names no load:

| [INDEX] | [FORM]                                                    | [WORKING_SET] | [ANON] | [VMRSS] | [TRIAL] |
| :-----: | :-------------------------------------------------------- | :-----------: | :----: | :-----: | :-----: |
|  [01]   | Third round's first draft: contrib, three stores, Grafana |      357      |  340   |   780   |   [L1]  |
|  [02]   | Session form, contrib Collector, Grafana not started      |      140      |  132   |   337   |   [L2]  |
|  [03]   | Session form, Collector built by `ocb`, after 2 minutes   |       97      |   90   |   206   |   [L4]  |
|  [04]   | The same after 60 minutes of the dev load                 |      140      |  131   |   248   |   [L9]  |
|  [05]   | Grafana while a developer reads                           |      198      |  187   |   423   |   [L1]  |
|  [06]   | vmalert and Alertmanager beside the stores, rules firing  |    8 and 18   |        |         |   [V6]  |

- Start: the four containers of the session form answered their health checks 0.39 s after four parallel `docker run` calls with images present, and Grafana answered 2.77 s after `docker start` on an empty volume and 0.94 s on its kept one [L5]
- First `up` downloads 42 MB for the `ocb` Collector gzipped and 41 MB for the three stores; Grafana's 467 MB compressed (1.89 GiB on disk) waits for the first `connect telemetry` [L5]
- A developer who never opens a dashboard pays about 150 MiB of working set in the guest after an hour, vmalert included, and one who opens one pays about 200 MiB more while it runs; the Mac pays what the guest touched, up to the guest's half of its memory (`DESIGN:508`), since a freed tmpfs left the VM processes' RSS where it was [L9]

Forms refused for `local`, each with the fact:
- No telemetry on `local`: `zirbana logs` would read another source, the zero-code layers would never run under `exec`, and a developer would first meet traces, derived dashboards, and an app's `alerts` in production
- A field or flag that turns it on: a second paradigm, where the session form's memory is measured
- One in-memory viewer (Aspire dashboard 13.6.5, otel-desktop-viewer v0.8.0, otel-tui v0.7.6): Aspire held 60 to 90 MiB [L8] but reads no PromQL, LogsQL, or provisioned file, so every derived dashboard and rule would take a second renderer and differ from production

## [04]-[MEMBERS]

### [04.1]-[RELEASES]

Newest release of each project read for this topic, refreshed through the GitHub API on 2026-11-25, none newer than the third round's reading:

| [INDEX] | [PROJECT]                          | [RELEASE]                                   | [DATE]     | [LICENSE]             |
| :-----: | :--------------------------------- | :------------------------------------------ | :--------- | :-------------------- |
|  [01]   | OpenTelemetry Collector core       | v0.166.0, `ocb` `cmd/builder/v0.166.0`      | 2026-11-24 | Apache-2.0            |
|  [02]   | Collector contrib and releases     | v0.166.0, image tags `0.166.0-<arch>` alone | 2026-11-24 | Apache-2.0            |
|  [03]   | Grafana Alloy                      | v1.22.0, Collector v0.164.0 inside          | 2026-11-13 | Apache-2.0            |
|  [04]   | VictoriaMetrics single-node        | v1.157.0, vmalert of the same release       | 2026-11-23 | Apache-2.0            |
|  [05]   | VictoriaLogs                       | v1.54.0                                     | 2026-11-13 | Apache-2.0            |
|  [06]   | VictoriaTraces                     | v0.13.0                                     | 2026-11-05 | Apache-2.0            |
|  [07]   | Alertmanager                       | v0.35.1                                     | 2026-11-24 | Apache-2.0            |
|  [08]   | Grafana                            | v13.3.2                                     | 2026-11-24 | AGPL-3.0              |
|  [09]   | VictoriaLogs Grafana plugin        | v0.34.0                                     | 2026-11-06 | Apache-2.0            |
|  [10]   | Mimir, as Grafana Cloud's store    | 3.2.6                                       | 2026-11-18 | AGPL-3.0              |
|  [11]   | OpenTelemetry Operator             | v0.163.0                                    | 2026-11-11 | Apache-2.0            |
|  [12]   | Semantic conventions               | v1.45.0; specification v1.63.0              | 2026-11-02 | Apache-2.0            |
|  [13]   | `opentelemetry-proto` (Rust)       | 0.33.1                                      | 2026-10-09 | Apache-2.0            |
|  [14]   | OpenTelemetry eBPF Instrumentation | v1.0.0                                      | 2026-10-30 | Apache-2.0            |
|  [15]   | ClickHouse, refused as the store   | v26.11.1.2942-stable                        | 2026-11-24 | Apache-2.0            |
|  [16]   | Sentry self-hosted, refused        | 26.11.0                                     | 2026-11-18 | FSL-1.1-Apache-2.0    |
|  [17]   | GlitchTip, refused                 | v7.0.0, on GitLab                           | 2026-11-09 | MIT                   |
|  [18]   | Bugsink, refused                   | 2.6.3                                       | 2026-11-06 | PolyForm-Shield-1.0.0 |

The third round's table also held Vector v0.62.0, ClickStack 2.47.0, SigNoz v0.151.0, Loki v3.7.10, Tempo v3.1.1, Pyroscope v2.4.4, `grafana/otel-lgtm` v0.41.1, OpenObserve v1.2.0, Quickwit v0.9.3, GreptimeDB v1.3.1, Parseable v3.2.7, Perses v0.55.1, Gatus v5.38.0, Uptime Kuma 2.5.12, ntfy v2.38.2, Aspire 17.0.0, otel-desktop-viewer v0.8.0, otel-tui v0.7.6, Lima v2.3.0, and `import-in-the-middle` 3.7.0, each refused or out of the form with the fact sections 04.3 and 05 keep.

### [04.2]-[SOURCES_OF_SIGNALS]

What each thing of a backend exposes at its newest release, and the Collector component that reads it, stability from each component's `metadata.yaml` at contrib v0.166.0:

| [INDEX] | [THING]          | [EXPOSES]                                                                 | [READ_BY]                                        | [STABILITY]            |
| :-----: | :--------------- | :------------------------------------------------------------------------ | :----------------------------------------------- | :--------------------- |
|  [01]   | App process, SDK | OTLP from the SDK, configured by `OTEL_*` alone                           | `otlp` receiver                                  | Stable                 |
|  [02]   | PostgreSQL 19.0  | Statistics views and its log; no metrics endpoint in the 19 release notes | `postgresql` receiver over SQL                   | Beta, tested 13 and 17 |
|  [03]   | PgBouncer 1.26.1 | `SHOW STATS`, `POOLS`, `SERVERS` on its admin console                     | `pgbouncer_exporter` v0.12.1 under `prometheus`  | Beta                   |
|  [04]   | Valkey 9.2.0     | `INFO`, `COMMANDLOG`, slowlog                                             | `redis` receiver                                 | Beta, tested Redis     |
|  [05]   | SeaweedFS 4.55   | Prometheus `/metrics` on `-metricsPort`, off by default                   | `prometheus` receiver                            | Beta                   |
|  [06]   | Traefik v3.8.0   | OTLP metrics and traces, OTLP logs behind `experimental.otlpLogs`         | `otlp` receiver                                  | Stable                 |
|  [07]   | Machine          | `/proc`, `/sys`, file systems                                             | `host_metrics` with `root_path`                  | Beta                   |
|  [08]   | Containers       | Docker's statistics API                                                   | `docker_stats`                                   | Alpha                  |
|  [09]   | Container output | Docker's `json-file` files                                                | `file_log` `container` operator                  | Beta                   |
|  [10]   | Machine logs     | The systemd journal                                                       | `journald`, running the host's `journalctl`      | Alpha                  |
|  [11]   | Daemons          | `logs/<name>.log` of the engine's folder (decision [236])                 | `file_log`                                       | Beta                   |
|  [12]   | Routes           | HTTP answers and certificates                                             | `http_check`, `httpcheck.tls.cert_remaining`     | Alpha, development     |
|  [13]   | Queues           | The work schema's tables over SQL                                         | `sql_query`                                      | Alpha                  |
|  [14]   | Exceptions       | Span events named `exception` with type, message, and stack               | `transform`, then the `count` connector          | Alpha                  |
|  [15]   | Cluster nodes    | `/var/log/pods/<ns>_<pod>_<uid>/<container>/<n>.log`, kubelet statistics  | `file_log` `container` operator, `kubelet_stats` | Beta                   |

Facts behind those rows that this round adds or corrects:
- Docker's documentation of `json-file` states that "these files are designed to be exclusively accessed by the Docker daemon" and that interacting with them "should be avoided" (`docs.docker.com/engine/logging/drivers/json-file/`, read 2026-11-25), and every API reader tried lost or repeated lines where `file_log` delivered each once [V1], [V2]; section 05.2 holds the comparison and its caveat
- `file_log`'s `retry_on_failure` is off by default, and with it off a full queue refused 32,723 records that were never retried, while with it on the receiver waited and refused none [V1]
- contrib v0.166.0 holds no rate-limiting processor among its 44 (`processor/` at the tag), so no Collector component bounds one producer's rate
- The `exceptions` connector's default dimensions are `exception.type` and `exception.message` (`connector/exceptionsconnector/factory.go#L31-L37`), and it writes each counter into a new resource with no attribute of the producing one (`connector_metrics.go#L153`), so two replicas merge into one series and a message holding an id makes a series per occurrence [V5]
- The `count` connector copies each producer's resource onto its counts (`connector/countconnector/connector.go#L84`) and counts span events by condition and attribute, writing delta sums (`counter.go#L139`)
- Mimir rejects delta metrics unless `otel_native_delta_ingestion` is set, experimental (`mimir@mimir-3.2.6:pkg/util/validation/limits.go#L397`), and VictoriaMetrics stores deltas as they arrive and recommends converting them, so every metric reaches a store cumulative

### [04.3]-[MEASURED]

Memory measured here in MiB, working set then `VmRSS`, idle after 60 to 120 s and at the end of the third round's load:

| [INDEX] | [MEMBER]                                         | [IDLE]                 | [LOADED]              | [TRIAL]    |
| :-----: | :----------------------------------------------- | :--------------------- | :-------------------- | :--------: |
|  [01]   | Collector contrib 0.165.0, `otlp_http` exporter  | 57 to 126, 206 to 215  | 76 to 145, 222 to 229 |    [T2]    |
|  [02]   | Collector contrib 0.165.0, `clickhouse` exporter | 234, 221               | 242, 228              |    [T3]    |
|  [03]   | VictoriaMetrics v1.157.0                         | 8 to 50, 20 to 48      | 42 to 46, 55          |    [T2]    |
|  [04]   | VictoriaLogs v1.54.0                             | 3 to 16, 12 to 13      | 45, 53                |    [T2]    |
|  [05]   | VictoriaTraces v0.13.0                           | 3 to 15, 12 to 14      | 63 to 64, 71          |    [T2]    |
|  [06]   | ClickHouse v26.11.1.2942, default configuration  | 721 to 764, 687 to 714 | 900 to 938, 855       |    [T3]    |
|  [07]   | ClickStack all-in-one 2.47.0                     | 1,352, 1,427           | Not run               |    [T7]    |
|  [08]   | `grafana/otel-lgtm` 0.41.1, whole                | 1,212 to 1,240, 1,377  | 1,185 to 1,189, 1,542 |    [T4]    |
|  [09]   | Grafana 13.3.2, unused plugins disabled          | 198 to 222, 423 to 433 | Not run               |    [T5]    |
|  [10]   | vmalert v1.157.0                                 | 3, 16                  | 8, rules firing       | [T6], [V6] |
|  [11]   | Alertmanager v0.35.1                             | 12, 35                 | 18, alerts routed     | [T6], [V6] |
|  [12]   | Collector by `ocb` v0.166.0, `local` receivers   | 39, 112                | 44, 117               |    [L3]    |
|  [13]   | Collector contrib 0.166.0, `file_log` and queue  | 69 to 73               | 72, 100,000 lines     |    [V1]    |
|  [14]   | Alloy v1.22.0, Docker API to OTLP                | 38 to 70               | 85 to 103             |    [V2]    |
|  [15]   | Mimir 3.2.6 monolithic, two producers            | Not run                | 148                   |    [V6]    |

Trials of this round, each in containers named `zirbana-trial-design-observation-3-*` on one Docker network, with the contrib image `0.166.0-arm64`:
- [V1]: a container on `json-file` wrote lines `seq=<n>` read by `file_log` with the `container` operator, offsets and a persistent sending queue in `file_storage`, exporting to VictoriaLogs; the store was stopped before the first line and started after:
  - With the queue holding the outage and the Collector killed by `SIGKILL` during it and restarted, all 20,000 lines arrived, 20,000 distinct, and the queue drained from 200 batches to 0
  - With a queue of 5 batches, `retry_on_failure` on, and a log file of 2 times 1 MB, 22,104 of 100,000 lines arrived, the receiver refused none, `enqueue_failed` counted 3,400 retried records, and the rest rotated away unread with no metric naming them
  - The same with `retry_on_failure` off delivered 500 lines, refused 32,723 that were never retried, and lost the rest to rotation
- [V2]: Alloy v1.22.0 on Docker's API, `loki.source.docker` to `otelcol.receiver.loki` to `otelcol.exporter.otlphttp` with a persistent queue (`otelcol.storage.file`, public preview), the container on Docker's `local` driver, the same outage:
  - With a queue counted in requests (5,000), each Loki entry became one request, 15,000 entries were rejected as "sending queue is full", and 5,000 of 20,000 arrived, the positions file having moved past the rejected ones
  - With `sizer = "items"`, `block_on_overflow = true`, and the process killed during the outage, 40,000 records arrived for 20,000 lines, each line twice, since the positions file restarted where the persistent queue had already held the lines
  - With a queue of 500 items and a log of 2 times 1 MB, 12,319 of 100,000 lines arrived
- [V3]: two `telemetrygen` producers through one Collector into a slow store (a counting Collector held to 0.05 or 0.1 CPU), a quiet one sending 1,202 spans over 60 s and a noisy one with 8 or 32 workers of 21-span traces:
  - Quiet alone delivered 1,202 of 1,202; beside the noisy one, with the memory limiter at 120 MiB and never reached, it delivered 1,196 to 1,202 through one pipeline and 1,194 to 1,198 through a pipeline per producer behind the `routing` connector
  - With the limiter at 45 MiB, so it refused, quiet delivered 1,100 through one pipeline, 582 through a pipeline per producer, and 982 through one pipeline with a persistent queue, so the limiter's refusal reached the producer that caused none in every form
- [V4]: a 256 MiB ext4 file attached to a loop device and mounted as a Docker volume of the `local` driver took a 400 MiB write to 225.8 MiB and refused the rest, the guest's root filesystem unchanged; Docker's `o=loop` option is refused by the kernel (`invalid argument`), so the loop device is set up before the volume, and the file, the device, and the volume were removed after
- [V5]: four exception events (two `TimeoutError` at one frame of app code on two lines, one `TimeoutError` under a `node_modules` frame at another, one `TypeError`) from two replicas through `transform` and the `count` connector gave three groups per replica, six series in all, each with its replica's `service.instance.id`; the `exceptions` connector beside it gave four series with no replica, one per message
- [V6]: two `telemetrygen` replicas of one service (`service.instance.id` `api.web.1` and `api.web.2`) sent a cumulative sum `payments.attempts` by `outcome` and a histogram `checkout.latency` through one Collector to VictoriaMetrics (`-opentelemetry.usePrometheusNaming`, promotion list of join [03]) and to Mimir 3.2.6 (`otel_metric_suffixes_enabled`, the same promotion list); two vmalert v1.157.0, one per store, read one rule file of four rules into one Alertmanager v0.35.1 on a kept volume, whose webhook reached a recording sink:
  - Every rule returned the same alerts with the same labels from both stores (`failing` by `service_name` and `deployment_environment_name`, `replicas` counting two `service_instance_id` values, `latency` over `checkout_latency_bucket`), so the names and labels of both stores matched as written; each rule tested `> 0` alone, and the second round's thresholds disagreed (section 09)
  - vmalert over VictoriaMetrics was restarted 4 s after its alerts went active, and each alert kept its `activeAt` of before the restart, and a rule of `for: 150s` pending across the restart fired at its first time, through `-remoteWrite.url` and `-remoteRead.url` on the store
  - `failing` resolved after its replica stopped, on both stores
  - Over VictoriaMetrics alone, with Alertmanager restarted on its kept volume during the run and a sink that reads each body, the sink received four posts: `failing` once firing and once resolved, `replicas` and `slow_hold` once firing each; a first sink that answered before reading the body took 284 posts of the same alerts, Alertmanager retrying each, so a receiver that answers before it commits is itself a source of repeats
- [V7]: a member of an export of `BASE` naming `opentelemetry-proto` 0.33.1 at `gen-tonic-messages` and `logs` beside `prost` 0.14.6, `hyper`, and `rand` 0.10.4 passed `cargo deny check` (cargo-deny 0.22.1) once the `anyhow` row named `prost-derive` among its wrappers; adding `with-serde` failed on a second `cpufeatures` through `const-hex`, and adding `trace` failed on second `rand`, `rand_core`, and `getrandom` through `opentelemetry_sdk`'s `trace`
- [V8]: GHCR and Docker Hub answered `manifest unknown` for contrib's index tag `0.166.0` at 07:10 UTC on 2026-11-25, and GHCR held `0.166.0-arm64`

The first three rounds' trials [T1] to [T14], [R1] to [R5], and [L1] to [L9] stand as their round recorded them, in `git show 01a8f6b:docs/research/observation.md` section 04.3: the store measurements above, the zero-code layers of Node 26, Python 3.15, and .NET 11 [T12] to [T14], the part receivers [T11], the journal through the host's `journalctl` [R3], the `fluentd` driver's outage held in `dockerd` [R1], metric naming [R4], an app deleting series through an empty `-deleteAuthKey` [R5], and the session form of `local` [L1] to [L9].

### [04.4]-[HOSTED]

Vendors a hosted form reaches, from each pricing page and OTLP guide read on 2026-11-24:

| [INDEX] | [VENDOR]      | [FREE_TIER]                                                        | [OTLP_ENDPOINT]                                                    | [AUTH]                     | [PAID_ENTRY]                  |
| :-----: | :------------ | :----------------------------------------------------------------- | :----------------------------------------------------------------- | :------------------------- | :---------------------------- |
|  [01]   | Grafana Cloud | 10k series, 50 GB each of logs, traces, profiles, 14 days, 3 users | `https://otlp-gateway-<region>.grafana.net/otlp/v1/<signal>`, HTTP | Basic `<instance>:<token>` | $19 a month and usage         |
|  [02]   | Honeycomb     | 20M events, 100M metric points, 2 triggers                         | `api.honeycomb.io:443`, EU `api.eu1.honeycomb.io`                  | `x-honeycomb-team`         | $150 a month                  |
|  [03]   | Datadog       | None on its pricing page                                           | `https://otlp.datadoghq.com/v1/<signal>`, HTTP alone               | `dd-api-key`               | $15 a host and $0.10 a GB     |
|  [04]   | Axiom         | 500 GB loaded, 25 GB kept, 30 days                                 | `https://<edge>/v1/<signal>`                                       | Bearer, `x-axiom-dataset`  | $25 a month and usage         |
|  [05]   | Dash0         | 14-day trial                                                       | `https://ingress.<region>.<cloud>.dash0.com/v1/<signal>`           | Bearer                     | $0.06 a million spans or logs |
|  [06]   | Better Stack  | 3 GB logs and traces kept 3 days, 30 GB metrics, 10 monitors       | `https://<host>/v1/<signal>`                                       | Bearer                     | $30 a month (EU)              |

Grafana Cloud, read on 2026-11-25 (`grafana.com/docs/grafana-cloud/send-data/otlp/otlp-format-considerations/`):
- It turns dots into underscores, adds the unit's suffix, `_total` to a monotonic sum, and `ratio` to a gauge of unit `1`, the same Prometheus naming VictoriaMetrics applies under `-opentelemetry.usePrometheusNaming`
- It promotes `service.instance.id`, `service.name`, `service.namespace`, `service.version`, `deployment.environment.name`, `container.name`, `cloud.*`, and `k8s.*` names to labels, puts other resource attributes in `target_info`, and names the promoted list as a `MimirOTLPConfiguration` resource a stack can change, so `zirbana.process` needs that setting where the engine writes join [03]
- It writes `service.namespace/service.name` as `job` and `service.instance.id` as `instance`, labels no portable rule reads
- Its free tier is the one that holds a team of three at production use, so `grafana.cloud()` is the first hosted form; every other vendor takes its own dashboard and alert model, a module each with its own renderer of the read plane of join [17]

## [05]-[QUESTIONS]

### [05.1]-[WHAT_REPORTS]

What each OpenTelemetry SDK reads with no code, at its newest release:

| [INDEX] | [SDK]                                          | [RELEASE]           | [ENDPOINT_AND_HEADERS]                                               | [DEFAULT_PROTOCOL]         | [CARDINALITY_LIMIT]                          |
| :-----: | :--------------------------------------------- | :------------------ | :------------------------------------------------------------------- | :------------------------- | :------------------------------------------- |
|  [01]   | `@opentelemetry/sdk-node`                      | 0.301.2, 2026-11-12 | `OTEL_EXPORTER_OTLP_*` and per-signal forms                          | `http/protobuf`, 4318      | 2,000 per stream (`MetricCollector.ts#L100`) |
|  [02]   | `opentelemetry-sdk` (Python)                   | 1.45.2, 2026-10-29  | The same, read only through the distro or `opentelemetry-instrument` | `grpc`, 4317               | 2,000 (`_view_instrument_match.py#L70`)      |
|  [03]   | `OpenTelemetry.Exporter.OpenTelemetryProtocol` | 1.21.0, 2026-11-11  | The same, through `IConfiguration` then the environment              | `grpc`, 4317               | 2,000 (`MeterProviderBuilderSdk.cs#L19`)     |
|  [04]   | `opentelemetry-otlp` (Rust)                    | 0.33.1, 2026-10-09  | The same                                                             | `http/protobuf` by feature | 2,000 (`metrics/internal/aggregate.rs`)      |

- Each SDK caps every metric stream at 2,000 attribute sets and folds the rest into one series marked `otel.metric.overflow`, the producer's own bound on the series it can make, read on each project's default branch on 2026-11-25
- No SDK accepts a prefix or another name, so `OTEL_*` is the configuration of a library whose standard fixes the names, outside decision [45]'s `ZIRBANA_` (`BRIEF:279`)
- Python and .NET default to gRPC, so the engine states `OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf` for one form across four languages, and leaves temporality at the specification's default, cumulative, which Mimir requires and VictoriaMetrics recommends (section 04.2)
- Declarative configuration (`OTEL_CONFIG_FILE`, schema v1.2.0) is read by JavaScript alone at its newest release and is Development in the specification, so variables are the one form all four read
- A span's size is unbounded by default, so the engine sets `OTEL_ATTRIBUTE_VALUE_LENGTH_LIMIT=32768`, `OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT=64`, `OTEL_SPAN_EVENT_COUNT_LIMIT=16`, and `OTEL_EVENT_ATTRIBUTE_COUNT_LIMIT=16`, where the batch processor already bounds a producer to one export in flight of at most 512 spans
- 32768 and not 4096, since Python prints the innermost frame last and the SDK cuts a value's end: at 4,096 characters a stack of 41 frames lost the app's frame and the exception line, while 11 and 21 frames kept it (second round, trial B, SDK 1.45.2)
- Those limits put a span's worst case near 10 MiB and 512 of them far past any machine, so the bound is the typical producer the engine measures, not the worst one: the memory limiter stays one limit every producer of a machine shares, which section 05.2 names

Zero-code instrumentation each base takes, from the OpenTelemetry Operator v0.163.0 (`internal/instrumentation/*.go`), as the third round settled with [T12] to [T14] and its second round:
- `node`: `@opentelemetry/auto-instrumentations-node` 0.83.1, with `--import` of `import-in-the-middle`'s `register-hooks.mjs` before the layer's `register.mjs`, which gave an ES module server its server and client spans with no warning, and `--enable-source-maps` for frames of app code
- `python`: `opentelemetry-distro` 0.66b2, its packages resolved per app against its lockfile with only the layer's `sitecustomize` folder ahead of site-packages, since the prepended layer replaced an app's pinned `requests`, `urllib3`, and `protobuf`
- `dotnet`: `opentelemetry-dotnet-instrumentation` v1.20.0, which ran on .NET 11.0.100
- `rust`: none exists; a Rust app gets its logs through join [04], its container's statistics, Traefik's per-router metrics and root span of each request, and spans inside it through its own `opentelemetry-otlp`, which reads the same variables
- The worker library opens each handler's span from `traceparent` (`SHAPE:566`), so worker spans join a request's trace with nothing added

The engine's own records, the question `KNOWN` names:
- `opentelemetry-otlp` 0.33.1 fails the bans, since its `http-proto` turns on `opentelemetry_sdk`'s `trace`, which names `rand` 0.9 beside the workspace's 0.10 (`behind/plan-07-crates.md` items 19 to 21)
- `opentelemetry-proto` 0.33.1 at `gen-tonic-messages` and `logs` passes them beside `prost` 0.14.6 once the `anyhow` row lets `prost-derive` name it [V7], so the engine encodes `ExportLogsServiceRequest` with `prost::Message` and posts it over the `hyper` of ledger row [35] as OTLP/HTTP protobuf, for `exec`'s lines (join [04] on `local`) and the engine's act records (join [16]) alike
- Its `trace` messages fail on the same `rand` [V7], so the engine writes no span until `opentelemetry_sdk` takes `rand` 0.10, which `open-telemetry/opentelemetry-rust#3808` (open, 2026-10-21, raising the SDK to Rust 1.85) does; each act record carries its act's id as `trace_id`, so spans of a later release join the same records
- An act record is written to the store before the act changes anything, as delivery's operation record (`behind/second-round-shape-whole.md` F3), and exported once the environment's Collector answers, at that act's end or at the start of any later act, each marked delivered, so a failed first `apply` stays readable from the store and `plan` provisions nothing to report itself (F12)

### [05.2]-[COLLECTION]

One OpenTelemetry Collector per machine, a distribution the catalog builds with `ocb` v0.166.0 and pins by digest (decision [524]):
- Its manifest holds `otlp`, `host_metrics`, `docker_stats`, `journald`, `file_log`, `http_check`, `postgresql`, `redis`, `prometheus`, and `sql_query` receivers; `memory_limiter`, `filter`, `transform`, `resource`, and `delta_to_cumulative` processors; the `count` connector; `otlp_http`; and `file_storage`
- The built distribution idled at 37 MiB of `anon` and 112 of `VmRSS` against contrib's 68 and 230 on one configuration, and downloads 42 MB against 104 [L3]; contrib publishes no index tag for 0.166.0 [V8], which a built image of the catalog's own sidesteps
- Alloy v1.22.0 is the strongest form that reads containers through Docker's API: its delivery through an outage lost 15,000 of 20,000 lines with a queue counted in requests and repeated all 20,000 after a kill with one counted in items, where `file_log` delivered every line once through the same kill [V1], [V2]; it also embeds Collector v0.164.0, two releases behind, and holds no `sql_query` (third round section 04.2), so it is refused
- Docker's own warning against reading `json-file` files stands as the caveat of join [04]: the files are the format Kubernetes' kubelet writes for every pod (`/var/log/pods`) and the format the Collector reads there, so one reader serves both schedulings, and a change of Docker's format is caught by the live case of the log path before a pinned Docker release rises

The delivery contract, each part with the trial that holds it (F5):

| [INDEX] | [FAILURE]                           | [HELD_BY]                                                                                                 | [TRIAL]     |
| :-----: | :---------------------------------- | :-------------------------------------------------------------------------------------------------------- | :---------: |
|  [01]   | The store stops                     | A persistent sending queue in `file_storage`, retrying with no deadline                                   |     [V1]    |
|  [02]   | The Collector is killed during that | Offsets and the queue in `file_storage`: every line once                                                  |     [V1]    |
|  [03]   | The queue fills                     | `file_log`'s `retry_on_failure` on, so the receiver waits and lines stay in their file                    |     [V1]    |
|  [04]   | A file rotates past the reader      | The container's own `max-size` times `max-file`: it loses its own oldest lines and no other container's   |     [V1]    |
|  [05]   | A loss of row [04]                  | A derived rule on `otelcol_exporter_enqueue_failed_log_records` marking the interval lines may be missing | [V1], [U15] |
|  [06]   | An app's SDK cannot export          | Its batch processor's queue (2,048 spans), dropping its own spans alone                                   | SDK default |

- Row [04] is the producer's own budget: rotation at its own cap drops its own lines while every other container's file holds its own, so a loud container cannot cost a quiet one its history [V1]
- No metric counts lines that rotate away unread [V1], so row [05] marks the interval, from the first refused enqueue to the queue's drain, as possibly incomplete, and names the machine and the containers whose file was full

Two producers on one Collector, the sharing rule of `queue-model.md` section 05 held against it (F1):
- No Collector setting bounds one producer's use of its memory: `memory_limiter` refuses every producer once the process passes its limit (`processor/memorylimiterprocessor/README.md#L27-L55`), and in [V3] its refusal cost the quiet producer 8 to 52 percent of its spans in each of three forms, a pipeline per producer the worst
- Each producer is bounded by its own SDK: one export in flight of at most 512 spans of bounded size (section 05.1), a queue of 2,048 that drops its own spans, and 2,000 series per instrument
- So the engine sizes each machine's Collector from what it measured, not from a worst case no machine holds (section 05.1): a base of 64 MiB plus 8 MiB a served process, raised from each store's observed rate at each apply, the plan refusing a machine whose memory cannot hold it, and the store's slowness reaches disk through the persistent queue, never memory
- With the limiter clear, the quiet producer delivered 1,194 to 1,202 of 1,202 beside a producer 500 times louder [V3], the rest within telemetrygen's own timeouts
- The sharing rule bites at the limiter itself: a producer that defeats its SDK's bounds (an app's own exporter configured by hand) can still reach it, and the plan names each process whose lockfile names an SDK the engine does not configure
- `cardinality_guardian` is no bound, since it detects growth and tags data it still ingests (F1, its README at v0.166.0 lines 51 to 216), so it leaves the manifest

### [05.3]-[STORES_AND_DISK]

The store is three servers, one per signal, with vmalert and Alertmanager beside them and Grafana on demand, together the telemetry instance of an environment:
- Each takes OTLP over HTTP at a path per signal (`/opentelemetry/v1/metrics`, `/insert/opentelemetry/v1/logs`, `/insert/opentelemetry/v1/traces`), so one exporter per signal writes each
- VictoriaMetrics serves the Prometheus query API that every rule and metric panel reads, and that Mimir under Grafana Cloud also serves [V6], with one difference at a threshold: `increase` over a series whose first sample already holds a count returned 6 on VictoriaMetrics and 0 on Mimir 3.2.6, and 6 against 6.5 over a counter grown from 0, until Mimir's `otel_created_timestamp_zero_ingestion_enabled` (experimental, `limits.go#L330`) brought it to 6.43 (second round, trial A), so the hosted form sets it, `count` is exact on VictoriaMetrics and extrapolated on Mimir, and [U3] holds burst and boundary cases; VictoriaLogs serves LogsQL with live tailing; VictoriaTraces serves Jaeger's and Tempo's query APIs
- The three idle at 14 to 81 MiB together and held about 155 MiB under load [T2], where one ClickHouse idles at 721 [T3] and ClickStack at 1,352 [T7]
- Each store runs with `-httpAuth.username` and `-httpAuth.password` from the secret store, VictoriaMetrics with `-deleteAuthKey`, and VictoriaLogs with `-delete.enable=false`, its default (each binary's `-help`)
- Profiles take no store: OTLP profiles are Development, and none of the ten companies needs them in a first year (`coverage.md` section 02 row [58])

Disk, as reservations and refusals apart (F3):
- `-retention.maxDiskUsagePercent` of VictoriaLogs and VictoriaTraces is a share of the filesystem holding their data, and `-storage.minFreeDiskSpaceBytes` of each store stops writes at a floor (each binary's `-help`), so neither reserves anything for PostgreSQL on a filesystem they share with it
- The engine gives the instance a filesystem of its own: an ext4 file of fixed size on the machine, attached to a loop device by a systemd unit the engine writes, mounted, and bound into the stores' volumes, so the stores can never take PostgreSQL's disk and their percentages read their own filesystem [V4]
- The filesystem is a quarter of the disk of the machine that holds the instance, at least 4 GiB, and all of a machine that holds nothing else, raised by `resize2fs` online when the machine grows; the plan prints its size and refuses a machine whose disk cannot hold it beside the baseline
- Inside it each store takes a fixed share: VictoriaLogs and VictoriaTraces `-retention.maxDiskSpaceUsageBytes`, which drops whole days and keeps the last two, and VictoriaMetrics, which holds no byte cap in single-node and only `-retentionPeriod` (1 month by default, `-help`), a `-retentionPeriod` the engine derives at each apply from its share and the store's measured growth, with `-storage.minFreeDiskSpaceBytes` as its floor
- No series cap bounds disk: `-storage.maxHourlySeries` is one limit for the whole store that drops excess series (`-help`), so at a release or rollout it would drop new series across apps and leave rules with no data; a derived rule on the share's days left fires before the floor is reached instead
- Each Collector's persistent queue takes its own bounded share of its machine's root disk, and each container's log its `max-size` times `max-file`, so every byte telemetry writes has an owner and a cap the plan sums
- What a store keeps is then what its share holds, and the plan prints each signal's days at the present rate, read from each store's size at the last apply
- Under `scheduling: 'cluster'` K3s's local-path provisioner enforces no size, so each store's volume is a `local` volume over the same loop filesystem on its node [U16]

The analytical store stays apart: telemetry and an app's analytical data on one ClickHouse fail the sharing rule on memory, disk, system logs, and restore point (third round section 05.5), so `DESIGN:252` changes and ClickHouse holds only what an app requests, a member no phase builds yet (`behind/product.md` F15).

### [05.4]-[IDENTITY_AND_RULES]

Identity of a signal, one schema for every store (F6):
- `service.name` is the app, `service.namespace` the backend, `deployment.environment.name` the environment, `service.instance.id` the container's name (`<app>.<process>.<replica>`) or the pod's, unique among replicas of one service as the semantic conventions ask, `service.version` the release, `zirbana.process` the process, and `zirbana.copy` a preview copy's label
- `service.version` stays out of the promotion list, since a promoted release label makes every series new at each release, and join [16]'s annotations carry the release; a pod's `service.instance.id` still renews series at each rollout under a cluster, which a store's series count reads as churn and no cap of this form drops
- A preview copy shares its environment's telemetry (`shape-whole.md` [new-16]), so `zirbana.copy` keeps its series apart, and a copy's alerts reach its pull request as comments, never an issue of the environment
- VictoriaMetrics promotes every resource attribute by default (`-opentelemetry.promoteAllResourceAttributes`, true), so the engine sets it false and names the list of join [03], which is Grafana Cloud's own default list less `service.version`, with `zirbana.process` and `zirbana.copy` added
- Two replicas stayed two series on both stores, and one rule counting `service_instance_id` values returned two on each [V6]

Conditions an app states and the engine derives, one closed set rendered into PromQL (F8):

| [INDEX] | [CONDITION]                                  | [READS]                       | [RENDERS_AS]                                                             |
| :-----: | :------------------------------------------- | :---------------------------- | :----------------------------------------------------------------------- |
|  [01]   | `count(instrument, { where, over, above })`  | A counter                     | `sum by (<by>) (increase(<name>_total{<where>}[<over>])) > <above>`      |
|  [02]   | `ratio(instrument, { where, over, above })`  | A counter                     | The `where` increase over the whole increase, by the same groups         |
|  [03]   | `percentile(instrument, p, { over, above })` | A histogram                   | `histogram_quantile(p, sum by (le, <by>) (rate(<name>_bucket[<over>])))` |
|  [04]   | `current(instrument, { where, above, for })` | A gauge or an up-down counter | `<name>{<where>} > <above>`, held `for` its duration                     |
|  [05]   | `absent(instrument, { over })`               | Any                           | `absent_over_time(...)` per group the instrument had in the last day     |

- `alert(when, { by, severity })` takes one condition or a list that all hold, `by` grouping every condition alike, and `severity` `'issue'` by default or `'page'`; `below` takes `above`'s place in any condition, and a condition stating both is refused at check
- No data is no firing in every condition but `absent`, which is the one way to alert on silence, so the Ledger's "balance past its clearing time" is `current` and "no batches for 15 minutes" is `absent`
- `<name>` is the instrument's name in Prometheus naming, since the unit is the app's and the definition never states it, so a duration condition renders one rule per unit suffix (`_seconds` against 2, `_milliseconds` against 2000, no suffix against 2), each matching only its own name
- A percentile reads the buckets the producer chose: the SDK's default boundaries are `[0, 5, … 10000]`, so an app's own histogram in seconds puts every value under 5 in one bucket and a p99 above 2 s fires always (second round F5, `specification/metrics/sdk.md#L757`); the plan names each `percentile` condition over an instrument of the app's own and states that its boundaries must straddle the threshold, and exponential histograms on both stores are [U21]
- The Marketplace's "failures > 5 and failure rate > 20% in 30 minutes" is `api`'s `paymentsFailing` of section 02, both conditions over one `by`
- Each derived rule of section 05.5 is a condition of this table over an instrument the engine knows, so derived and stated rules are one form in one file
- Every language prints one document for an `alerts` record, since each condition is a builder of plain data generated from one Rust type (`SHAPE.md` section 02 rule [05]), and none of `alert`, `count`, `ratio`, `percentile`, `current`, or `absent` is a reserved word in TypeScript, Python, C#, or Rust

One evaluator in every environment (F9, `shape-whole.md` row [new-10]):
- vmalert reads the rule file over the environment's metric store, with `-remoteWrite.url` and `-remoteRead.url` set to it, both of which its documentation requires to restore alert state after a restart, and kept `activeAt` and a pending `for` through a restart in [V6]
- On a machine it notifies one Alertmanager on a kept volume, which groups, repeats, and resolves; on `local` it notifies nobody, and the CLI and MCP read its `/api/v1/alerts`
- Under a hosted form the same vmalert reads the vendor's Prometheus query endpoint with `-datasource.basicAuth.*` and writes its state there, so no rule enters the vendor's alerting and the change of Grafana Cloud's alerting on new stacks reaches no form here (SW-F10); its parity on a real stack is [U3]
- Grafana evaluates nothing in any environment

### [05.5]-[DERIVED_DASHBOARDS_AND_RULES]

Each from a statement the definition already holds, every rule a condition of section 05.4:

| [INDEX] | [SOURCE]           | [DASHBOARD]                                                            | [RULES_WITH_NO_ROW]                                                                                                                                       |
| :-----: | :----------------- | :--------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Routed process     | Rate, errors, and duration by `http.route`, from SDK and Traefik       | `ratio` of server errors above 5 percent over 10 minutes; `percentile` 0.99 above the route's `timeout` or 2 s, status 101 left out                       |
|  [02]   | Worker             | Handled, retried, and dead work, handler duration, queue depth and age | `count` of dead work above 0; `current` of the oldest message above its timeout by attempts                                                               |
|  [03]   | Part member        | One per member, written with the catalog                               | Part unreachable; connections above 80 percent; Valkey memory above 90 percent                                                                            |
|  [04]   | Machine            | CPU, memory, disk, network                                             | Disk above 85 percent; memory above 90 percent for 10 minutes                                                                                             |
|  [05]   | Container          | Memory against its limit, restarts                                     | Memory above 90 percent of its limit; a restart loop                                                                                                      |
|  [06]   | Route              | Probe answers from inside and outside, certificate days left           | Probe failing twice from outside, severity `page`; certificate under 14 days                                                                              |
|  [07]   | Exceptions         | Groups by type and frame, first and last seen                          | `count` of a group above 0 over 5 minutes where none was seen the day before                                                                              |
|  [08]   | Engine's acts      | Annotations of every act from its records                              | An `apply` that failed                                                                                                                                    |
|  [09]   | Telemetry itself   | Collector queues and refusals, each store's share used                 | `absent` of a machine's Collector for 5 minutes; enqueue refusals, the interval of 05.2 [05]; a Watchdog always firing; a store's share under 3 days left |
|  [10]   | `alerts` of an app | A panel per alert                                                      | Each as stated                                                                                                                                            |

Thresholds are the engine's defaults, the same in every environment, and no row tunes them; a process field enters only once a company of `coverage.md` shows the need.

Error tracking (F7):
- A fault's identity is its group: a hash of `service.name`, `exception.type`, and the top frame of app code (function and file, no line, frames under `node_modules` or `site-packages` skipped), which the `transform` processor writes on each exception event from its stack, with per-language frame patterns as data of each base
- Two `TimeoutError` faults at two frames are two groups, one fault on two lines is one, and a message holding an id adds no series [V5]
- The `count` connector counts events by type and group with the producer's resource, so replicas and Collectors are distinct writers, and `delta_to_cumulative` keeps the count cumulative with `max_streams` unset, since past that limit it drops new streams for every app of its Collector (README at v0.166.0, lines 30 to 32); the groups are bounded by the app's own code, a type times the frames of app code that throw it
- Python prints its innermost frame last, so the `transform` reads a Python stack from its end and a Node or .NET stack from its start, each base's pattern as data
- The `transform` writes `exception.group` on the span as well as on its event, since VictoriaTraces stores an event's attributes under `event:event_attr:<name>:<index>` and its Jaeger API found a trace by a span attribute and not by an event's (second round, trial D)
- An alert of row [07] names its group; the relay reads a representative event of that group from the trace store through the read plane, with its stack, trace id, and first and last time, into the group's issue, and reopens the closed issue of a group that fires again
- So the count, its window, and recurrence come from the counter, the stack from its correlated event, and incident state from the issue, three owners apart
- No Sentry protocol enters: Sentry self-hosted refuses to install under 7,000 MB with errors alone, and GlitchTip makes no issue of an OTLP record (third round section 05.3)
- Exceptions a process writes only to its output (an uncaught crash's stack) reach the log store as lines, and the container's restart loop rule carries its last lines into its issue

### [05.6]-[ALERTS_AND_PROBES]

Where an alert goes (F9, `shape-whole.md` rows [new-10] and [new-11]):
- Alertmanager sends every alert, firing and resolved, to the relay, whose table commits each by fingerprint and start time before it answers, so a repeat or a resolve out of order changes one issue once
- The relay opens, comments on, and closes one issue per fingerprint in the definition's repository through the GitHub App the first apply makes, assigns it to the account's people, and retries GitHub from its table, so GitHub's downtime delays an issue and loses none
- Alertmanager sends alerts of severity `page` to each `oncall` receiver as well, PagerDuty through its own receiver; mail is no destination, since GitHub already mails each issue's assignees and `mail` is the request builder of the mail category (`SHAPE.md` rule [04])
- The issue is one destination: incident state is Alertmanager's notification log on its kept volume and the relay's table
- A person closing an issue whose alert still fires is a silence: the relay sets an Alertmanager silence on that alert until it resolves, so a closed issue stays closed and the next firing after a resolve opens it again
- One issue per Alertmanager group, not per fingerprint, and derived inhibitions (a part unreachable mutes the rules of every app that needs it, a machine absent mutes its containers' and parts'), so one PostgreSQL outage is one issue
- A Watchdog rule fires always; the relay answers `hooks.<zone>/health` with 503 once 5 minutes pass with no Watchdog notification, and the outside probe reads that address, so a dead vmalert, Alertmanager, or instance machine opens an issue from outside; with no `hooks` host the relay writes the heartbeat into the Worker's KV every 5 minutes, 288 writes a day
- On a public repository an issue holds the alert's name, severity, environment, group, and times, and the `zirbana` command that reads the rest through the interface of section 05.7, since a stack, a message, or a `by` value in a public issue is public
- PagerDuty's free plan holds 5 users and 100 SMS or calls a month; Opsgenie stopped selling on 2025-06-04 and Grafana OnCall OSS was archived on 2026-03-24, so neither is a member

How a route is probed (F10):
- Inside: every machine's Collector probes every route of its environment through `http_check` every 30 s
- Outside, where the zone is at Cloudflare: one Worker per backend on a cron trigger each minute, probing at most 40 routes an invocation and the rest in turn, so a route is probed every `ceil(routes / 40)` minutes, since the free plan allows 50 subrequests and 6 open connections an invocation and 5 cron triggers an account (`developers.cloudflare.com/workers/platform/limits/`, read 2026-11-25)
- The 10 subrequests left take one change of state: an installation token minted from the App's key, the issue found, and the issue opened or closed, further changes waiting for the next minute; state sits in one Workers KV key read each minute and written on a change alone, inside the free plan's 1,000 writes a day
- The Worker fetches one known address of Cloudflare's own before its routes, so a failure of its own network is no failure of a route
- A sixth backend on one Cloudflare account is refused at planning, naming the account's five triggers
- Outside, where the zone is elsewhere: a scheduled job of the generated workflow on the `ubuntu-slim` runner, every 5 minutes on a public repository and every 30 on a private one, where 1,440 jobs a month at $0.002 a minute take $2.88 of the Free plan's $12 of compute, reporting only on a change of state; the plan prints the minutes it spends, and since GitHub delays or drops scheduled jobs under load and disables a public repository's schedules after 60 days with no activity, the daily drift job enables the probe's workflow again and the plan states the delay
- A backend with no zone has no route to probe

### [05.7]-[READING]

One observation interface, which the CLI and the MCP call by name and each form implements (F11):

| [INDEX] | [CAPABILITY]                       | [SELF_HOSTED]                                   | [GRAFANA_CLOUD]                                  |
| :-----: | :--------------------------------- | :---------------------------------------------- | :----------------------------------------------- |
|  [01]   | Logs of a name, with `--follow`    | LogsQL, live tail of VictoriaLogs               | LogQL, Loki's tail                               |
|  [02]   | A named panel as numbers           | PromQL over VictoriaMetrics                     | The same PromQL over Mimir                       |
|  [03]   | Traces of a route above a duration | Jaeger API of VictoriaTraces                    | TraceQL of Tempo                                 |
|  [04]   | Firing alerts                      | vmalert's `/api/v1/alerts`                      | The same vmalert                                 |
|  [05]   | Exception groups                   | PromQL for counts, the trace store for an event | The same, Tempo for an event                     |
|  [06]   | Retention left per signal          | Each store's size against its share             | The vendor's usage against its plan              |
|  [07]   | Dashboards                         | Provisioned files                               | Grafana's HTTP API under a service account token |

- `zirbana logs <name>` and the MCP's tools read through this interface for a machine, part, app, process, or daemon of any machine, every replica merged; Docker's own log file, the journal, and a daemon's file stay the source only for the telemetry instance's own containers and the Collector, which cannot report a failure of themselves
- `zirbana connect telemetry` holds an SSH forward to Grafana, starting it where none runs, and prints `http://127.0.0.1:<port>`; under a hosted form it prints the vendor's address
- Only the first build's two forms implement the interface, and every other vendor of section 04.4 enters as a module implementing all seven rows before it is offered (F11)

### [05.8]-[COMPANIES]

The ten companies of `coverage.md` section 01, and what serves each with no second file and no code moved:

| [INDEX] | [COMPANY]          | [OBSERVES]                                                    | [SERVED_BY]                                                                                       |
| :-----: | :----------------- | :------------------------------------------------------------ | :------------------------------------------------------------------------------------------------ |
|  [01]   | Marketplace        | Failure rate per payment method and webhook, composite alerts | `alert([count, ratio], { by })` over its own counter                                              |
|  [02]   | Tenant SaaS        | Query plan flips, connection recycling, then an EU region     | PostgreSQL and PgBouncer dashboards; the EU environment holds its own instance                    |
|  [03]   | AI product         | Model call traces, cost per key, time to first token          | Traces through Python's layer and its GenAI instrumentations; `percentile` on its own histogram   |
|  [04]   | Ledger             | Balances past clearing time, queue lag, lock waits            | `current` and `absent` conditions, queue age by `sql_query`, `pg_locks`                           |
|  [05]   | Device fleet       | Connection and stream errors per device, broker health        | Logs and stream lag; a device id as a metric label overflows at 2,000 per instrument by design    |
|  [06]   | Media pipeline     | Cost per rendition, worker backlog, spot interruptions        | Worker dashboards; cost and spot events unserved                                                  |
|  [07]   | Analytics product  | Ingest lag, ClickHouse health                                 | Worker and route rules; its ClickHouse is an app request with its member's dashboard              |
|  [08]   | Mobile backend     | Push fan-out, upload limits                                   | Worker dashboards and route rules                                                                 |
|  [09]   | Shop               | W3C trace context, dashboards across regions with alerts      | Traces end to end; one view across a residency cell's regions through one `grafana.cloud()` stack |
|  [10]   | Developer platform | SLO-watched rollouts, a status page, webhook delivery         | Release annotations and route rules; probes in turn past 40 routes; a status page unserved        |

- Rows [05], [06], and [10] leave a broker outside the catalog, cost, and a public status page unserved, each a category of `coverage.md` section 04.1 of its own
- On `local` each reads the same dashboards and rules as its production, and its `alerts` evaluate in vmalert on a developer's computer before they reach a pager

The company that breaks the central assumption, that each producer's own bounds keep one Collector clear of its limit, is the device fleet (second round section 2): an ingest app on one machine taking 3 million devices' readings, each a span or a metric with the device's id. Traced through the form:
- Its SDK folds device ids past 2,000 per instrument into one overflow series, so its metric store stays bounded and its per-device metrics are lost by design
- Its spans, one per reading, outrun the Collector of its machine: each process holds one export in flight, but a hundred replicas on one machine hold a hundred, and the engine's sizing of section 05.2 then asks more memory than the machine has and refuses the plan by name
- What serves it is what serves its data: per-device readings are the app's own time series, a stream or an analytical store it requests (`coverage.md` rows [51], [53]), and observation keeps the ingest app's own health, sampled; the form gives it no per-device observation, and `OTEL_TRACES_SAMPLER` set per process is the one field such a company would ask for, held against the ten companies before it enters

### [05.9]-[COST]

What the default costs the company with no money:
- Dollars: nothing a month; every member is free software, alerts use GitHub's notifications through the App, and the outside probe runs on Cloudflare's free plan or inside the Free plan's Actions compute
- Sign-ups: none beyond the code host and DNS vendor accounts the definition already names
- Memory on its one machine, idle: about 115 to 125 MiB of working set for the Collector built by `ocb` (36 to 45), the three stores (53 in `shape-whole.md` section 04.2), vmalert (8), and Alertmanager (17) [V6], under load about 200 more for the stores and the Collector [T2], and about 200 to 270 more while Grafana runs; `shape-whole.md` section 04.2 measured day one whole at about 730 MiB idle on a machine of 4 GB, which this adds about 25 to
- Disk: the instance's filesystem, a quarter of the machine's disk and at least 4 GiB
- Memory on a developer's computer: about 150 MiB of working set in its guest after an hour of a dev load, vmalert included, and about 200 more while Grafana runs

What the same company pays grown:
- On its own machine for telemetry, the cost of that machine, and nothing more
- On Grafana Cloud, nothing under 10,000 series and 50 GB a month of logs and of traces with 3 users, then $19 a month and $6.50 per 1,000 series beyond, with vmalert and Alertmanager still on its machines

### [05.10]-[OPEN]

Each question that stays open, with the one run or owner's choice that closes it:

| [INDEX] | [QUESTION]                                                                                                                                                                           | [CLOSED_BY]                                                                                                                      |
| :-----: | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------- |
|  [U3]   | vmalert over Grafana Cloud's Prometheus endpoint with remote write and created-timestamp zero ingestion, burst and boundary cases of `count`, its dashboards by API, and Loki's tail | One free stack: the rule file of [V6] fired and resolved there, one dashboard written, one `logs --follow` read                  |
|  [U7]   | A Cloudflare Worker on a cron trigger probing 40 routes and opening an issue through the App's token                                                                                 | One Worker on the account the definition's zone names                                                                            |
|  [U8]   | `pgbouncer_exporter` v0.12.1 reads PgBouncer 1.26.1 under a `stats_users` entry                                                                                                      | One run beside the member's image                                                                                                |
|  [U9]   | OBI v1.0.0 captures spans of a Rust app whose TLS is `rustls`                                                                                                                        | One run beside a `rustls` server; until then a Rust app's inner spans need its own SDK setup                                     |
| [U13]   | `exec -- bash` and a Node or Python REPL stay usable with input on the terminal and output on two raw pseudo-terminals                                                               | One `exec` of each                                                                                                               |
| [U15]   | The interval rule of section 05.2 row [05] fires on the outage of [V1]'s second case                                                                                                 | [V1] rerun with the Collector's own metrics scraped into VictoriaMetrics and the rule read                                       |
| [U16]   | A K3s `local` persistent volume over the loop filesystem holds a store's share under a cluster                                                                                       | One StatefulSet of VictoriaLogs on K3s v1.37.2 over such a volume, filled past its size                                          |
| [U17]   | A persistent sending queue counted in bytes                                                                                                                                          | One `sizer: bytes` queue with `file_storage` on contrib v0.166.0, filled during an outage                                        |
| [U18]   | The relay's memory beside the instance                                                                                                                                               | The relay's first slice, measured on the same guest                                                                              |
| [U20]   | Alertmanager on a kept volume sends no second notification of an alert it notified before a restart                                                                                  | [V6]'s last case with the restart placed after the sink's first post, read by its timestamps                                     |
| [U21]   | One `percentile` rule over a base-2 exponential histogram returns one answer on both metric stores, and which SDKs read `OTEL_EXPORTER_OTLP_METRICS_DEFAULT_HISTOGRAM_AGGREGATION`   | The second round's trial A with that aggregation, and each SDK's source at the releases of section 05.1                          |
| [U22]   | Traefik's request duration of a websocket or streamed route, against the derived p99 rule                                                                                            | One Traefik v3.8.0 route holding a websocket open for 60 s                                                                       |
| [U19]   | The `exec` guard keeping Node's layer to the app's process, since `NODE_OPTIONS` reaches `npm` and its children                                                                      | A run of `exec api -- npm run dev` and `npm test` under a guard that starts the SDK in the process `entry` or a dev server names |

## [06]-[DRAFTED_ROWS]

Rows in the form of `DESIGN.md` section 16, for the directing session. Each replaces the third round's row of its number unless it says otherwise:

> | [new-1] | Telemetry is a category every environment holds with no row, `local` in the form of [new-15]: one Collector on each machine and one telemetry instance per environment of VictoriaMetrics, VictoriaLogs, VictoriaTraces, vmalert, and Alertmanager on a filesystem of its own, with Grafana started on demand, placed by the environment's derived placement or `place(telemetry, { on })`, a move of which `shape-whole.md` [new-5] derives by copying the filesystem while the Collectors' queues hold their records; under `scheduling: 'cluster'` each store stays one server on one node; each store takes a basic-auth credential from the secret store and the Collectors of every machine reach it by name over the tailnet; replaces row [11] of `DESIGN.md` section 06.1 and its lines 250 to 252, and amends decisions [31] and [216] | One store per signal idled at 14 to 81 MiB for three where ClickHouse idled at 721 MiB, the tailnet's subnet route reaches every container of a machine so a network of its own isolates nothing across machines, and a store's cluster form is a choice of replication and query, not of scheduling (`research/observation.md` sections 03 and 05.3, F2) |

> | [new-2] | The engine sets in every app process `OTEL_EXPORTER_OTLP_ENDPOINT` at its machine's Collector, `OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf`, `OTEL_LOGS_EXPORTER=none`, `OTEL_ATTRIBUTE_VALUE_LENGTH_LIMIT=32768`, `OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT=64`, `OTEL_SPAN_EVENT_COUNT_LIMIT=16`, `OTEL_EVENT_ATTRIBUTE_COUNT_LIMIT=16`, `OTEL_PYTHON_LOG_CORRELATION=true` for `python`, `OTEL_NODE_RESOURCE_DETECTORS=env,host,os,process` for `node`, `OTEL_SERVICE_NAME` as the app's name, and `OTEL_RESOURCE_ATTRIBUTES` holding `service.namespace` as the backend, `deployment.environment.name`, `service.instance.id` as the container's or pod's name, `service.version` as the release, and `zirbana.process`; a container's `env` stating an `OTEL_` name replaces the engine's for that container; amends decision [45] and `DESIGN:202` | No SDK reads a prefix, two default to gRPC, replicas need `service.instance.id` to stay apart, a span's size is unbounded by default, and a 4 KiB value limit cut a Python stack's last frame, which names its fault (`research/observation.md` sections 04.2, 05.1, [V6]) |

> | [new-3] | Each container's log driver is `json-file` with `max-size` and `max-file` from its limits, `tag`, and `labels`, and each machine's Collector reads `/var/lib/docker/containers` through `file_log`'s `container` operator with `add_metadata_from_filepath: false`, its own container excluded, only containers labelled with its backend kept, `retry_on_failure` on, and offsets in `file_storage`, as it reads `/var/log/pods` under a cluster; each exporter holds a persistent sending queue in `file_storage` retried with no deadline, and a derived rule marks the interval its queue refused; replaces the `local` driver of decision [211] and `DESIGN:699-700` | Through a store outage and a kill of the Collector every line arrived once, a full queue with the receiver's retry off lost 32,723 records, and Alloy on Docker's API lost 15,000 of 20,000 lines in one form and repeated all of them in another (`research/observation.md` [V1], [V2]) |

> | [new-4] | Each catalog member states its telemetry: PostgreSQL a role with `pg_monitor` read by the `postgresql` receiver, PgBouncer a `stats_users` entry read by `pgbouncer_exporter`, Valkey an ACL user allowed `info` alone read by the `redis` receiver, SeaweedFS `-metricsPort` scraped by `prometheus`, Traefik OTLP metrics and traces to its machine's Collector, and the queue's tables read by `sql_query`; amends decisions [265] and [454] | No member but Traefik exposes OTLP, and each receiver is the contrib component for that protocol (`research/observation.md` section 04.2, [T11]) |

> | [new-5] | The Collector is a distribution the catalog builds with `ocb` from a manifest of the components `research/observation.md` section 05.2 names, published as an image and pinned by digest, one container per machine with the host's root read-only, Docker's socket, and the host's `journalctl` run through `root_path`, reached by apps on 4318 and publishing no host port, a DaemonSet under `scheduling: 'cluster'`; its memory limit is a base plus each served process's SDK bound, and a machine that cannot hold it is refused at planning | The built distribution idled at 37 MiB of anonymous memory against contrib's 68, contrib publishes no index tag for 0.166.0, and the memory limiter's refusal reached a producer that caused none in each of three forms (`research/observation.md` [L3], [V3], [V8]) |

> | [new-6] | The base copies the OpenTelemetry Operator's auto-instrumentation layer for `node`, `python`, and `dotnet` into each image and sets its variables, `--import` of `import-in-the-middle`'s `register-hooks.mjs` before the layer's `register.mjs` and `--enable-source-maps` for Node, Python's packages resolved per app against its lockfile with only `sitecustomize` ahead of site-packages, and leaves it out where the app's lockfile names that language's SDK; under `exec` of `local` the engine keeps each layer for this computer's platform in its own folder and sets the same variables | Stands from the third round with source maps added for the exception group's frame (`research/observation.md` sections 05.1, 05.5) |

> | [new-7] | Grafana reads files the engine writes under `/etc/grafana/provisioning`: three datasources with their credentials and one dashboard per environment, app, part member, and machine, with unused bundled datasource plugins disabled and the VictoriaLogs plugin baked into its pinned image; it evaluates no rule and runs `expiring('1h', { renew: 'activity' })` from `connect telemetry` or an MCP read in every environment; under `grafana.cloud()` the same dashboards are written through Grafana's HTTP API | Disabling unused plugins took Grafana from 534 to 222 MiB idle, and it answered 0.94 s after a start on its kept volume (`research/observation.md` [T5], [L5]) |

> | [new-8] | `oncall` of an environment lists destinations, each a vendor module's value (`pagerduty.service`), which receive alerts of severity `page`; every alert, of either severity, reaches the relay from Alertmanager, and the relay commits it by fingerprint and start time and opens, assigns, comments on, closes, and reopens one issue per Alertmanager group in the definition's repository through the GitHub App of `shape-whole.md` [new-11], retrying GitHub from its table; a closed issue whose alert fires sets a silence until it resolves; derived inhibitions mute the rules a part or machine outage implies; a Watchdog rule's heartbeat answers the relay's `hooks.<zone>/health`, which the outside probe reads; on a public repository an issue holds no stack, message, or label value; replaces `alerts` of an environment, and amends decision [24] and `shape-whole.md` [new-10] | A condition and a destination are two concepts, an issue is one destination while incident state is Alertmanager's notification log and the relay's table, and with no silence, inhibition, or heartbeat a closed issue reopened, one outage opened ten issues, and a dead evaluator alerted nobody (`research/observation.md` section 05.6, F9, second round F2 and F7) |

> | [new-9] | Every route is probed from every machine's Collector every 30 s and from outside: by one Cloudflare Worker per backend on a cron trigger each minute where its zone is at Cloudflare, at most 40 routes an invocation and the rest in turn, its state in one Workers KV key written on a change, a sixth backend on one account refused; and by a scheduled job of the generated workflow on `ubuntu-slim` otherwise, every 5 minutes on a public repository and every 30 on a private one; each reports a change of state alone, opening or closing an issue through the App's installation token, and also reads the relay's `hooks.<zone>/health`, the Watchdog's heartbeat; the daily drift job enables the probe's workflow again where GitHub disabled it; the plan prints each route's interval and the minutes spent | The free plan allows 50 subrequests and 6 connections an invocation and 5 cron triggers an account, and a probe every 30 minutes takes $2.88 of the Free plan's $12 (`research/observation.md` section 05.6, F10) |

> | [new-10] | An exception's group is a hash of service, `exception.type`, and the top frame of app code, function and file, which a `transform` processor writes on each exception event from its stack by per-base frame patterns; the `count` connector counts events by type and group with the producer's resource, `delta_to_cumulative` keeps it cumulative with no `max_streams`, the group is written on the span too, a Python stack is read from its end, a group first seen fires a rule, and the relay writes a representative event's stack, trace id, and first and last time into the group's issue, its stack left out on a public repository; no Sentry protocol enters | The `exceptions` connector's defaults made a series per message and merged replicas, where a group by frame gave one series per fault and replica (`research/observation.md` [V5], F7) |

> | [new-11] | An app's `alerts` is a record of `alert(when, { by, severity })`, `when` one condition or a list that all hold, each condition one of `count`, `ratio`, `percentile`, `current`, and `absent` over an OpenTelemetry instrument with `where`, `over`, `for`, and `above` or `below`; every derived rule is a condition of the same set; the engine renders each into PromQL over Prometheus naming with suffixes, matching the instrument's name with an optional unit suffix, and sets VictoriaMetrics and a hosted store to one naming and one promotion list | `above` and `below` could not state the Marketplace's composite rule, and one rule file returned the same alerts and labels over VictoriaMetrics and Mimir at `> 0`, a new series' count matching only with Mimir's created-timestamp zero ingestion set, which the hosted form sets (`research/observation.md` sections 05.3, 05.4, [V6], F8) |

> | [new-12] | Every act of the engine writes its record to the store before it changes anything, and exports it with its warnings and errors as OTLP log records, its act's id as `trace_id`, to the environment's Collector once one answers, at that act's end or a later act's start, marking each delivered; it encodes `opentelemetry-proto`'s log messages with `prost` and posts them over `hyper`, and writes no span until `opentelemetry_sdk` takes `rand` 0.10 | `opentelemetry-otlp` fails the bans on a second `rand`, `opentelemetry-proto`'s log messages pass them, and the first `apply` creates the Collector that would receive its own report (`research/observation.md` section 05.1, [V7], F12) |

> | [new-13] | One observation interface serves the CLI and the MCP: logs of a name with follow, a named panel as numbers, slow traces of a route, firing alerts, exception groups, retention left, and dashboards, each implemented per form in its store's own language; `zirbana logs <name>` and `zirbana connect telemetry` read through it, and a vendor's form is offered only once it implements every capability; amends phase [07] slice S16 | A hosted form that replaced VictoriaLogs left `logs` reading a store that no longer existed (`research/observation.md` section 05.7, F11) |

> | [new-14] | The telemetry instance takes a filesystem of its own, an ext4 file of a quarter of its machine's disk and at least 4 GiB, all of a machine that holds nothing else, on a loop device a systemd unit attaches, raised online as the machine grows; VictoriaLogs and VictoriaTraces take `-retention.maxDiskSpaceUsageBytes` of a share of it, VictoriaMetrics a `-retentionPeriod` derived at each apply from its share and measured growth with `-storage.minFreeDiskSpaceBytes` as its floor, a rule on the days left, each Collector's queue and each container's log a bounded share of its machine's disk, and the plan prints each share and each signal's days at the present rate | The stores' percentages and floors read their containing filesystem and reserve nothing for PostgreSQL, and a loop filesystem refused a write past its size with the root filesystem unchanged (`research/observation.md` section 05.3, [V4], F3) |

> | [new-15] | On `local` the Collector, the three stores, and vmalert are development parts of the session, started by `up` or `exec` beside its parts and removed at session end with their volumes kept, on a filesystem of 1 GiB in the guest, vmalert notifying nobody; Grafana is `expiring('1h', { renew: 'activity' })`, started by `connect telemetry` or an MCP read, its image pulled at that first start; amends row [06] of `DESIGN.md` section 11's lifetimes (`DESIGN:1034`) | The session form held 140 MiB of working set after an hour against 357 idle for five containers, and vmalert evaluates the rule file of every environment (`research/observation.md` section 03.1, [L1] to [L9], [V6]) |

> | [new-16] | `exec` holds its process's standard output and error as two raw pseudo-terminals, one each with output processing off, the window size copied and `SIGWINCH` forwarded, and leaves its input on the terminal, writes each line unchanged to its own output or error, and exports each with ANSI escapes removed as one OTLP log record with that process's resource attributes and its stream through [new-12]'s encoder to the Collector its environment publishes on `127.0.0.1`; amends decision [473] | A process under `exec` writes to a terminal no Collector reads, one pseudo-terminal for all streams merged them and echoed typed input where one each kept them apart with the program's colors, and the log messages pass the bans where `opentelemetry-otlp` fails them (`research/observation.md` section 03.1, [V7]) |

> | [new-17] | `deny.toml`'s `anyhow` row names `prost-derive` among its wrappers, with its reason: `prost`'s derive macro names `anyhow` at build time and no crate of the workspace returns it | `opentelemetry-proto`'s log messages need `prost`, whose derive names `anyhow`, and the row otherwise refuses the crate outright (`research/observation.md` [V7]); new |

Each row of the third round this file drops: none; [new-8]'s `alerts` of an environment becomes `oncall`, [new-11]'s `above` and `below` become the condition set, [new-14]'s percentages become a filesystem of its own, and [new-12]'s spans become records.

## [07]-[CHANGES]

Lines of the specs that change:
- `DESIGN:239` row [11] of section 06.1 becomes `Telemetry | Environment | VictoriaMetrics, VictoriaLogs, VictoriaTraces | ClickHouse | Endpoint per machine | Server or vendor`, and `DESIGN:249-252` say ClickHouse is analytical alone and telemetry is one store per signal with one evaluator
- `DESIGN:202` gains one line: telemetry variables are OpenTelemetry's own names, which the engine sets
- `DESIGN:699-700` and decision [211] take `json-file`, and decision [216]'s one network per project gains the instance's network of its own
- `DESIGN:1262` decision [31] loses "telemetry stores in ClickHouse, outside the first build"
- `DESIGN:1685` decision [454] loses "SeaweedFS's metrics port stays off until the telemetry category", and decision [265]'s flags gain `-metricsPort`
- `DESIGN:1034` row [06] of section 11 names the telemetry instance among development parts, and decision [473] gains [new-16]'s output path
- `SHAPE:129-145` gains `oncall` (vendors' destinations of a page; none: the repository's issues), and `place` takes `telemetry` passed uncalled
- `SHAPE:150` names `telemetry` beside `postgres` and `cache` as a builder `place` takes
- `SHAPE:169-185` app fields gain `alerts`, a record of `alert` values, with `alert`, `count`, `ratio`, `percentile`, `current`, and `absent` among the imports
- `SHAPE:393-394` `connect` names telemetry, and `logs` reads the observation interface
- `SHAPE:403-405` gain that `exec` exports its process's output and `up` starts the telemetry instance of `local` with its parts, Grafana excepted
- `SHAPE:437` section 05.1 gains a line that every process also receives OpenTelemetry's own variables
- `SHAPE:817` the absent list gains a collector file, dashboard JSON, alert rules, and a probe list
- `shape-whole.md:150` has `grafana.cloud()`'s ruler and alert manager evaluate and route the rules, where vmalert and Alertmanager stay on the environment's machine under every form here, so that line changes
- `shape-whole.md` section 02.2's `alerts: [pagerduty.service(...)]` becomes `oncall`, section 02.7 row [14] loses `instance(telemetry, 'main', { retention })`, and its rows [new-10] and [new-11] stand as [new-8] and [new-9] here amend them

Landed code these change, read at `BASE`:
- `crates/planner/src/docker.rs:119` writes `HostConfigLogConfig { typ: Some("local") }` for every container, which [new-3] replaces with `json-file` and its options, with its plan tests
- `crates/catalog/src/object_storage/seaweedfs.rs:19` flags gain `-metricsPort` under [new-4]
- `deny.toml`'s `anyhow` row gains `wrappers = ["prost-derive"]` under [new-17], with the first crate that names `opentelemetry-proto`
- No code reads or writes an `OTEL_` name, an `alerts` field, or `oncall` today, so [new-2], [new-11], and [new-8] add to `document`, `catalog`, and each container's plan, and `exec`, absent at `BASE`, takes [new-16] where it enters in phase [06]

## [08]-[PHASE]

Decision [71] builds observation with the first machine, so it enters as its own phase beside phase [07], `[O1]` to `[O3]` in `STANDARD.md` section 06, slices in the order they can be built:

| [INDEX] | [SLICE]                   | [BUILDS]                                                                                           | [WAITS_ON]                                                              |
| :-----: | :------------------------ | :------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------- |
|  [01]   | O1 records                | [new-17] and [new-12]'s encoder in `drivers`, then [new-16] in `exec`, under `local` first         | Phase [06] slice S11                                                    |
|  [02]   | O1 variables and logs     | [new-2] in each container's plan and `exec`, [new-3] in `planner/src/docker.rs`                    | Nothing                                                                 |
|  [03]   | O1 Collector              | [new-5]: the `ocb` manifest, its image, and the configuration renderer per machine and for `local` | Nothing                                                                 |
|  [04]   | O1 instance               | [new-1], [new-14], and [new-15] as one catalog member, the loop filesystem in the machine baseline | Phase [07] slice S6 for a machine; nothing for `local`                  |
|  [05]   | O2 parts                  | [new-4] per member                                                                                 | Phase [06] slices S5 to S8, and [U8]                                    |
|  [06]   | O2 rules                  | [new-11] in `document` and the generators, the renderer to PromQL, vmalert in the instance         | O1 instance                                                             |
|  [07]   | O2 Grafana and dashboards | [new-7]                                                                                            | O1 instance                                                             |
|  [08]   | O2 zero-code              | [new-6] in each base, and each layer for this computer under `exec`                                | Phase [07] slices S7 to S9, and [U19]                                   |
|  [09]   | O3 alerts                 | [new-8]: Alertmanager, the relay's alert table and its issues                                      | O2 rules, the relay's first slice, the App of `shape-whole.md` [new-11] |
|  [10]   | O3 probes and errors      | [new-9] and [new-10]                                                                               | Phase [07] slice S12 routes, O3 alerts, and [U7]                        |
|  [11]   | O3 reading                | [new-13]: the interface, `logs`, `connect telemetry`, then MCP tools in phase [09]                 | O1 instance, phase [07] slice S16                                       |
|  [12]   | Hosted form               | `grafana.cloud()` implementing [new-13], in phase [10]                                             | O3 reading, and [U3]                                                    |

- O1 runs beside phase [07]'s early slices, O2 lands before phase [07] closes so the first app on a machine reports, and O3 follows the relay
- Tests are golden documents of each renderer (Collector configuration, the rule file in PromQL from an `alerts` record, Grafana's files, `OTEL_*` per process) and live cases on Docker: [V1]'s outage and kill, [V5]'s groups, and [V6]'s restart each stay as a case of `live-tests` (decision [65])
- Phase [06]'s plan section 02.2 row [13], the log export `exec` owed with no passing tree, is closed by slice O1 records

## [09]-[SECOND_ROUND]

This round landed the twelve faults of the previous second round by another runner (`behind/second-round-observation.md`), each with its outcome:

| [INDEX] | [FAULT]                                                                           | [OUTCOME]                                                                                                                            |
| :-----: | :-------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------- |
|  [F1]   | One Collector's memory limit mistaken for isolation between producers             | Landed: [V3] showed the limiter's refusal reaching a quiet producer in every form, so the bound is each SDK's and the sizing of 05.2 |
|  [F2]   | No join from other machines' Collectors to the stores, and a cluster form assumed | Landed: names over the tailnet with basic auth, single stores under a cluster, the move derived                                      |
|  [F3]   | Percent and floor flags taken for disk bounds                                     | Landed: a loop filesystem of the instance's own [V4], shares inside it                                                               |
|  [F4]   | Docker's private files read where an API reader exists                            | Refused with [V1] and [V2]: Alloy on Docker's API lost or repeated lines; Docker's warning kept as the caveat                        |
|  [F5]   | No delivery contract beyond the Collector stopping                                | Landed: section 05.2's six rows, each tried                                                                                          |
|  [F6]   | No replica identity, and naming alone taken for portability                       | Landed: `service.instance.id`, one promotion list, [V6]                                                                              |
|  [F7]   | Exceptions grouped by type and message, no replica, no stack                      | Landed: groups by frame [V5], the relay's representative event                                                                       |
|  [F8]   | `above` and `below` could not state a composite or windowed rule                  | Landed: the condition set of 05.4                                                                                                    |
|  [F9]   | Two evaluators, and the code host as incident state                               | Landed: one vmalert with state restore [V6], Alertmanager, the issue as one destination                                              |
| [F10]   | The outside probe's cost and limits                                               | Landed: 40 routes an invocation, state on change, 30 minutes on a private repository                                                 |
| [F11]   | Changing an exporter left the read plane on the old store                         | Landed: the interface of 05.7, a form offered only once it implements every row                                                      |
| [F12]   | Acts reported through a forward some acts lack                                    | Landed: records in the store first, exported once a Collector answers                                                                |

A fresh Opus reader then took this draft with its purpose alone and returned `fix`, keeping the form and its refusals and naming sixteen faults, each with a run or a source; each is landed here but where a row says otherwise:

| [INDEX] | [FAULT]                                                                                           | [OUTCOME]                                                                                                                         |
| :-----: | :------------------------------------------------------------------------------------------------ | :-------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `increase` over a new series gave 6 on VictoriaMetrics and 0 on Mimir, so a threshold differs     | Landed: created-timestamp zero ingestion on the hosted form, `count` exact on one store and extrapolated on the other, [U3]       |
|  [02]   | A public repository's issues publish stacks, messages, and label values                           | Landed: such an issue holds names, times, and the command that reads the rest                                                     |
|  [03]   | A 4 KiB value limit cut a Python stack's last frame, the one that names its group                 | Landed: 32768, span counts bounded instead, Python stacks read from their end                                                     |
|  [04]   | Metrics have a time retention alone, and a store-wide series cap drops new series at a release    | Landed: a derived `-retentionPeriod`, no series cap, `service.version` unpromoted, a days-left rule                               |
|  [05]   | Default histogram boundaries make a p99 above 2 s fire always, and units differ                   | Landed: a rule per unit suffix, the plan naming each condition over the app's own buckets; exponential histograms [U21]           |
|  [06]   | Preview copies' series merge and their alerts reach the environment's issues                      | Landed: `zirbana.copy`, a copy's alerts as comments on its pull request                                                           |
|  [07]   | No silence, inhibition, or watchdog                                                               | Landed: a closed issue sets a silence, derived inhibitions, one issue per group, a Watchdog read from outside                     |
|  [08]   | The derived p99 rule fires on websocket and streamed routes                                       | Landed: status 101 left out, the route's `timeout` as the threshold; Traefik's duration of such a route is [U22]                  |
|  [09]   | Pipes cost every program its terminal, where one raw pseudo-terminal per stream kept all apart    | Landed: two raw pseudo-terminals under `exec`, escapes removed from the record                                                    |
|  [10]   | The Collector's sizing stated no number, and the worst case of a span is unbounded in practice    | Landed: span and event count limits, a measured base and step, the shared limit named                                             |
|  [11]   | `delta_to_cumulative` under `max_streams` drops other apps' new groups                            | Landed: `max_streams` unset, groups bounded by app code; a cap per service at the producer refused, since it is code per language |
|  [12]   | VictoriaTraces finds no trace by an event's attribute                                             | Landed: the group written on the span too                                                                                         |
|  [13]   | GitHub disables a public repository's schedules after 60 days and delays them under load          | Landed: the drift job enables them again, the plan states the delay                                                               |
|  [14]   | `share`, `value`, and `mail` already name other concepts                                          | Landed: `ratio`, `current`, and no mail destination                                                                               |
|  [15]   | CRI lines under K3s, a wrong decision cited, a variable restating a default, regions across cells | Landed: each in its line                                                                                                          |
|  [16]   | Log lines carry no trace id                                                                       | Landed: log correlation variables and `trace_id` parsed from JSON lines                                                           |

- What changed in the form: the condition words, the disk model of metrics, the exception group's frame and where it is written, the alert path's silence, inhibition, grouping, and heartbeat, the terminal under `exec`, and the span limits
- What stood under both readings: OpenTelemetry at the boundary, one built Collector per machine reading `json-file`, three Victoria stores on a filesystem of their own, one vmalert with remote read and write, Alertmanager to the relay's issues, the act records, the refusals of Alloy, ClickHouse, and Sentry, and no row in any environment
- What neither settled: a hosted stack's parity ([U3]) and Alertmanager's repeats across a restart ([U20])
