# [PEERS_OBSERVATION]

Peer inventory of observation and delivery: every project covering a telemetry pipeline, telemetry stores and reading, dashboards and alerts as code, uptime and probes, error tracking, and CI and delivery from a merge, as of 2026-11-29. Under the owner's ruling of 2026-11-29 Zirbana mines each peer for how it does its job (data model, configuration and rule model, key decisions, failure modes) and rebuilds a better form of its own in Rust, running a peer as itself only where it is a runtime or service whose rebuild would be absurd. Each inventory row names its GitHub repository as `owner/repo`, and its license, newest release, release date, and last push were read through `gh` and the GitHub API on 2026-11-29 from `https://github.com/<owner>/<repo>`; projects hosted elsewhere and facts outside a repository take a row of section 08. Worth-mining paths were read from each repository's tree at its default branch that day, and a mining pass confirms each mechanism in source. Each mechanism line states the project's design as its README and tree show it, and a line no source holds is marked unresolved. Scratch output (metadata, trees, searches) sits under `<scratchpad>/peers-observe/`. This file decides nothing.

Columns of every inventory:
- `[ACTIVITY]` is Maintained (a push within 30 days and a release within 12 months), Maintenance (pushes, no release in 12 months), Archived (the repository says so), or Dead (the vendor ended the project)
- `[AS_IS]` is Yes where the peer is a runtime or service Zirbana runs as itself (the Collector, a telemetry store, a CI host's runner), Part where Zirbana runs only a piece of it, and No where Zirbana mines it and builds its own
- `[WORTH_MINING]` names the design to study and its paths in the repository of the same row

## [01]-[TELEMETRY_PIPELINE]

### [01.1]-[INVENTORY]

| [INDEX] | [REPOSITORY]                                          | [FORM]                       | [LICENSE]  | [RELEASE]                    | [DATE]     | [ACTIVITY]  |
| :-----: | :---------------------------------------------------- | :--------------------------- | :--------- | :--------------------------- | :--------- | :---------- |
|  [01]   | `open-telemetry/opentelemetry-collector`              | Go library and `ocb` builder | Apache-2.0 | v0.166.0                     | 2026-11-23 | Maintained  |
|  [02]   | `open-telemetry/opentelemetry-collector-contrib`      | Go components                | Apache-2.0 | v0.166.0                     | 2026-11-24 | Maintained  |
|  [03]   | `open-telemetry/opentelemetry-collector-releases`     | Six distribution images      | Apache-2.0 | v0.166.0                     | 2026-11-24 | Maintained  |
|  [04]   | `grafana/alloy`                                       | Go binary, image             | Apache-2.0 | v1.22.0                      | 2026-11-13 | Maintained  |
|  [05]   | `vectordotdev/vector`                                 | Rust binary, image           | MPL-2.0    | v0.62.0                      | 2026-11-16 | Maintained  |
|  [06]   | `fluent/fluent-bit`                                   | C binary, image              | Apache-2.0 | v5.2.1                       | 2026-11-25 | Maintained  |
|  [07]   | `fluent/fluentd`                                      | Ruby daemon                  | Apache-2.0 | v1.20.1                      | 2026-10-26 | Maintained  |
|  [08]   | `rotel-dev/rotel`                                     | Rust binary                  | Apache-2.0 | v0.2.7                       | 2026-10-30 | Maintained  |
|  [09]   | `open-telemetry/otel-arrow`                           | Rust dataflow engine, Go     | Apache-2.0 | `rust/otap-dataflow/v0.67.0` | 2026-11-23 | Maintained  |
|  [10]   | `influxdata/telegraf`                                 | Go agent                     | MIT        | v1.40.4                      | 2026-11-23 | Maintained  |
|  [11]   | `redpanda-data/connect`                               | Go stream processor          | Unstated   | v4.120.0                     | 2026-11-27 | Maintained  |
|  [12]   | `tenzir/tenzir`                                       | C++ pipeline engine          | Apache-2.0 | v6.23.3                      | 2026-11-26 | Maintained  |
|  [13]   | `honeycombio/refinery`                                | Go sampling proxy            | Apache-2.0 | v3.5.1                       | 2026-11-23 | Maintained  |
|  [14]   | `aws-observability/aws-otel-collector`                | Collector distribution       | Unstated   | v0.51.0                      | 2026-10-29 | Maintained  |
|  [15]   | `signalfx/splunk-otel-collector`                      | Collector distribution       | Apache-2.0 | v0.165.1                     | 2026-11-19 | Maintained  |
|  [16]   | `SumoLogic/sumologic-otel-collector`                  | Collector distribution       | Apache-2.0 | v0.165.0-sumo-0              | 2026-11-11 | Maintained  |
|  [17]   | `observIQ/bindplane-otel-collector`                   | Collector distribution       | Apache-2.0 | v1.113.1                     | 2026-11-23 | Maintained  |
|  [18]   | `SigNoz/signoz-otel-collector`                        | Collector distribution       | AGPL-3.0   | v0.144.19                    | 2026-11-26 | Maintained  |
|  [19]   | `elastic/elastic-agent` (EDOT inside)                 | Agent with a Collector       | ELv2       | v9.5.7                       | 2026-11-23 | Maintained  |
|  [20]   | `open-telemetry/opentelemetry-ebpf-instrumentation`   | eBPF binary, image           | Apache-2.0 | v1.0.0                       | 2026-10-30 | Maintained  |
|  [21]   | `grafana/beyla`                                       | Grafana's build of [20]      | Apache-2.0 | v3.44.0                      | 2026-11-25 | Maintained  |
|  [22]   | `open-telemetry/opentelemetry-go-instrumentation`     | eBPF agent for Go            | Apache-2.0 | v0.25.0                      | 2026-11-20 | Archived    |
|  [23]   | `open-telemetry/opentelemetry-ebpf-profiler`          | eBPF profiler                | Apache-2.0 | None                         | None       | Maintained  |
|  [24]   | `coroot/coroot-node-agent`                            | eBPF exporter                | Apache-2.0 | v1.38.3                      | 2026-11-17 | Maintained  |
|  [25]   | `pixie-io/pixie`                                      | eBPF platform on Kubernetes  | Apache-2.0 | `release/cloud/v0.1.9`       | 2025-01-24 | Maintenance |
|  [26]   | `odigos-io/odigos`                                    | eBPF instrumentation         | Unresolved | Unresolved                   | Unresolved | Unresolved  |
|  [27]   | `open-telemetry/opentelemetry-operator`               | Kubernetes operator          | Apache-2.0 | v0.164.0                     | 2026-11-25 | Maintained  |
|  [28]   | `open-telemetry/opentelemetry-injector`               | Zig shared library           | Apache-2.0 | v0.12.1                      | 2026-11-19 | Maintained  |
|  [29]   | `open-telemetry/opentelemetry-js-contrib`             | Node instrumentations        | Apache-2.0 | Per package                  | 2026-11-12 | Maintained  |
|  [30]   | `open-telemetry/opentelemetry-python-contrib`         | Python distro                | Apache-2.0 | Per package                  | 2026-11-19 | Maintained  |
|  [31]   | `open-telemetry/opentelemetry-dotnet-instrumentation` | .NET profiler agent          | Apache-2.0 | v1.20.0                      | 2026-11-20 | Maintained  |
|  [32]   | `open-telemetry/opentelemetry-java-instrumentation`   | Java agent                   | Apache-2.0 | v2.34.0                      | 2026-11-18 | Maintained  |
|  [33]   | `open-telemetry/opentelemetry-rust`                   | Rust crates                  | Apache-2.0 | `opentelemetry-0.33.1`       | 2026-10-09 | Maintained  |

- Grafana Agent reached end of life on 2025-11-01, and Promtail's long-term support ended in early 2026, each replaced by Alloy (section 08 rows [01] and [02])
- OBI is Beyla donated to OpenTelemetry in 2025, its v1.0.0 published on 2026-10-30, and Go auto-instrumentation now states that it merges into OBI and is no longer maintained
- Odigos's repository answered 404 through the GitHub API on 2026-11-29 and a search found no successor
- Rust holds no zero-code instrumentation: OBI is the one route to spans of a Rust app with no SDK, and its capture of `rustls` traffic is trial [U9] of `observation.md`

### [01.2]-[DESIGN]

| [INDEX] | [MECHANISM]                                                                            | [WORTH_MINING]                                                                                                 | [AS_IS] |
| :-----: | :------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------- | :-----: |
|  [01]   | Pipelines of receivers, processors, exporters, connectors in one built binary          | Persistent queue and batching: `exporter/exporterhelper/internal/queue/persistent_queue.go`, `.../queuebatch/` |   Yes   |
|  [02]   | One component per protocol, OTTL for transforms, `file_storage` for offsets            | `pkg/stanza/fileconsumer/internal/fingerprint`, `.../checkpoint`, `pkg/ottl`, `connector/countconnector`       |   Yes   |
|  [03]   | `ocb` manifests per distribution                                                       | `distributions/otelcol-otlp/manifest.yaml`, `distributions/otelcol-k8s/manifest.yaml`                          |  Part   |
|  [04]   | Collector components as a live graph under its own configuration language              | Component controller `internal/runtime`, Docker log source `internal/component/loki/source/docker`             |   No    |
|  [05]   | Sources, VRL transforms, sinks, with memory or disk buffers per sink                   | Disk buffer `lib/vector-buffers/src/variants/disk_v2`, reload `src/topology/running.rs`                        |   No    |
|  [06]   | Input, filter, output plugins over chunks buffered in memory and on disk               | Chunk store `lib/chunkio`, `src/flb_input_chunk.c`, `src/flb_storage.c`                                        |   No    |
|  [07]   | Tag routing through buffered output plugins                                            | Superseded by [06] for the same design                                                                         |   No    |
|  [08]   | OTLP receive and export in Rust over bounded channels, processors in Python or Rust    | `src/bounded_channel.rs`, `src/topology`, `src/receivers`, `rotel_rust_processor_sdk`                          |   No    |
|  [09]   | OpenTelemetry's own Rust pipeline over Arrow batches, a controller and channels        | `rust/otap-dataflow/crates/` (`channel`, `controller`, `config`, `control-channel`)                            |   No    |
|  [10]   | Plugin agent with input, processor, aggregator, output stages                          | None beyond [02]                                                                                               |   No    |
|  [11]   | Declarative stream processor with Bloblang mappings                                    | None for telemetry                                                                                             |   No    |
|  [12]   | Security pipelines in its own query language                                           | None for this area                                                                                             |   No    |
|  [13]   | Tail sampling that holds whole traces before deciding                                  | `collect`, `sample`, and `route` packages                                                                      |   No    |
|  [14]   | `ocb` build adding AWS exporters                                                       | None beyond [03]                                                                                               |   No    |
|  [15]   | `ocb` build adding Splunk exporters                                                    | None beyond [03]                                                                                               |   No    |
|  [16]   | `ocb` build adding Sumo Logic exporters                                                | None beyond [03]                                                                                               |   No    |
|  [17]   | `ocb` build managed remotely through OpAMP                                             | Remote configuration through OpAMP, paths unresolved                                                           |   No    |
|  [18]   | `ocb` build adding a ClickHouse exporter for SigNoz                                    | None beyond [03]                                                                                               |   No    |
|  [19]   | Elastic's Collector inside its agent                                                   | None beyond [03]                                                                                               |   No    |
|  [20]   | eBPF probes on network syscalls and per-runtime uprobes emitting spans and RED metrics | `bpf/generictracer`, `bpf/gotracer`, `bpf/logenricher`                                                         |   Yes   |
|  [21]   | [20] with Grafana's defaults                                                           | None beyond [20]                                                                                               |   No    |
|  [22]   | Go uprobes per library version                                                         | Superseded by [20]                                                                                             |   No    |
|  [23]   | Whole-host stack sampling across runtimes                                              | Profiles leave the form: OTLP profiles are Development                                                         |   No    |
|  [24]   | eBPF container metrics as a Prometheus exporter                                        | Container and TCP metrics with no app change, paths unresolved                                                 |   No    |
|  [25]   | Kubernetes-native eBPF capture into in-cluster tables                                  | None                                                                                                           |   No    |
|  [26]   | Unresolved                                                                             | Unresolved                                                                                                     |   No    |
|  [27]   | Webhook injecting per-language init containers and variables into pods                 | `autoinstrumentation/{nodejs,python,dotnet}`, `internal/instrumentation/{dotnet,helper,exporter}.go`           |  Part   |
|  [28]   | `LD_PRELOAD` library setting instrumentation variables per runtime at process start    | `src/config.zig`, `src/dotnet.zig`, the per-runtime detection beside them                                      |   No    |
|  [29]   | `auto-instrumentations-node` loaded by `--import`                                      | Its `register` entry and `import-in-the-middle` hook order                                                     |  Part   |
|  [30]   | `opentelemetry-distro` with `sitecustomize`                                            | Distro's configurator and `opentelemetry-instrument`                                                           |  Part   |
|  [31]   | CLR profiler and startup hooks                                                         | Its environment variable contract                                                                              |  Part   |
|  [32]   | Java agent attached at JVM start                                                       | None: Java is no base of the product                                                                           |   No    |
|  [33]   | SDK, OTLP exporter, and `opentelemetry-proto` messages                                 | `opentelemetry-proto` messages, linked already for act records                                                 |  Part   |

### [01.3]-[CATEGORY]

Strongest peer: the OpenTelemetry Collector, built per machine by `ocb` from its contrib components, which `observation.md` already chose and measured; OBI is the strongest zero-code capture and the one that reaches a Rust app.

Route: the Collector and OBI run as themselves; the configuration renderer, the manifest, and every join of `observation.md` section 03 are Zirbana's own Rust.

Best ideas to take:
- Persistent sending queue and file offsets that survive a kill (Collector, `exporterhelper` and `fileconsumer`), held in `observation.md` trial [V1]
- File fingerprints over the first bytes of a file in place of inode and path, so a rotated file is never read twice (Collector `fingerprint`, Fluent Bit `chunkio`)
- Disk buffer per sink with acknowledged deletes (Vector `disk_v2`)
- Bounded channels end to end, so pressure reaches the producer in place of memory (Rotel, OTAP dataflow)
- Process-start injection of instrumentation variables with no image change (OpenTelemetry injector), a form for daemons and `exec` processes on a machine
- Whole-trace tail sampling that waits for a trace's last span (Refinery), the field the device fleet of `BRIEF.md` would ask for

What every peer lacks:
- No pipeline bounds one producer's share of a shared process: each refuses all producers at its memory limit, as trial [V3] of `observation.md` showed for the Collector
- No pipeline reads its configuration from a declaration of what runs: every one takes a hand-written file, which Zirbana derives
- No peer instruments a Rust app with no code, OBI excepted, and OBI's TLS capture of `rustls` is unproven

Paths a deep-mining pass reads:
- `open-telemetry/opentelemetry-collector`: `exporter/exporterhelper/internal/queue/`, `exporter/exporterhelper/internal/queuebatch/`, `service/internal/graph/`
- `open-telemetry/opentelemetry-collector-contrib`: `pkg/stanza/fileconsumer/`, `extension/storage/filestorage/`, `processor/transformprocessor`, `processor/tailsamplingprocessor`
- `vectordotdev/vector`: `lib/vector-buffers/src/variants/disk_v2`, `src/topology/`
- `rotel-dev/rotel`: `src/bounded_channel.rs`, `src/topology`
- `open-telemetry/otel-arrow`: `rust/otap-dataflow/crates/channel`, `rust/otap-dataflow/crates/controller`
- `open-telemetry/opentelemetry-ebpf-instrumentation`: `bpf/generictracer`, `bpf/gotracer`
- `open-telemetry/opentelemetry-injector`: `src/`

What no peer covers, Zirbana's to build: every join of `observation.md` section 03 written from one statement, the per-machine sizing from measured producer bounds, and the export of act records and `exec` output before a Collector exists.

Built code and phases it reshapes:
- `crates/planner/src/variables.rs` sets the `OTEL_*` variables and `crates/planner/src/docker.rs` the `json-file` log driver; both stand, since both follow the Collector's own contract
- Phase [O] slice O1 Collector stays a built distribution; the injector of row [28] is a candidate for the `exec` layers of slice O2 zero-code in place of a layer folder per platform, to be tried
- Rotel and OTAP dataflow are the Rust pipelines a later rebuild of the Collector would start from, neither holding `file_log`, `sql_query`, or `http_check` today (section 08 row [06])

## [02]-[STORES_AND_READING]

### [02.1]-[INVENTORY]

| [INDEX] | [REPOSITORY]                              | [FORM]                                | [LICENSE]  | [RELEASE]             | [DATE]     | [ACTIVITY] |
| :-----: | :---------------------------------------- | :------------------------------------ | :--------- | :-------------------- | :--------- | :--------- |
|  [01]   | `VictoriaMetrics/VictoriaMetrics`         | Go binary, image; vmalert inside      | Apache-2.0 | v1.157.0              | 2026-11-23 | Maintained |
|  [02]   | `VictoriaMetrics/VictoriaLogs`            | Go binary, image                      | Apache-2.0 | v1.55.0               | 2026-11-27 | Maintained |
|  [03]   | `VictoriaMetrics/VictoriaTraces`          | Go binary, image                      | Apache-2.0 | v0.13.0               | 2026-11-05 | Maintained |
|  [04]   | `VictoriaMetrics/victorialogs-datasource` | Grafana plugin                        | Apache-2.0 | v0.35.0               | 2026-11-27 | Maintained |
|  [05]   | `prometheus/prometheus`                   | Go binary, image                      | Apache-2.0 | v3.16.0               | 2026-11-05 | Maintained |
|  [06]   | `thanos-io/thanos`                        | Go components over object storage     | Apache-2.0 | v0.42.5               | 2026-10-27 | Maintained |
|  [07]   | `cortexproject/cortex`                    | Go microservices                      | Apache-2.0 | v1.22.0               | 2026-11-20 | Maintained |
|  [08]   | `grafana/mimir`                           | Go, monolithic or microservices       | AGPL-3.0   | mimir-3.2.6           | 2026-11-18 | Maintained |
|  [09]   | `grafana/loki`                            | Go, monolithic or microservices       | AGPL-3.0   | v3.7.11               | 2026-11-27 | Maintained |
|  [10]   | `grafana/tempo`                           | Go, monolithic or microservices       | AGPL-3.0   | v3.1.1                | 2026-10-21 | Maintained |
|  [11]   | `grafana/pyroscope`                       | Go                                    | AGPL-3.0   | v2.4.4                | 2026-11-20 | Maintained |
|  [12]   | `grafana/grafana`                         | Go server, image                      | AGPL-3.0   | v13.3.2               | 2026-11-24 | Maintained |
|  [13]   | `grafana/docker-otel-lgtm`                | One image: Collector and LGTM         | Apache-2.0 | v0.41.2               | 2026-11-27 | Maintained |
|  [14]   | `SigNoz/signoz`                           | Go and TypeScript over ClickHouse     | Open core  | v0.152.0              | 2026-11-26 | Maintained |
|  [15]   | `openobserve/openobserve`                 | Rust over Parquet in object storage   | AGPL-3.0   | v1.2.0                | 2026-11-24 | Maintained |
|  [16]   | `ClickHouse/ClickStack` (HyperDX)         | TypeScript over ClickHouse            | MIT        | `@hyperdx/app@2.47.0` | 2026-11-23 | Maintained |
|  [17]   | `ClickHouse/ClickHouse`                   | C++ server                            | Apache-2.0 | v26.9.42.15-stable    | 2026-11-29 | Maintained |
|  [18]   | `uptrace/uptrace`                         | Go over ClickHouse and PostgreSQL     | AGPL-3.0   | v2.1.0                | 2026-11-14 | Maintained |
|  [19]   | `quickwit-oss/quickwit`                   | Rust over object storage              | Apache-2.0 | v0.9.3                | 2026-10-22 | Maintained |
|  [20]   | `GreptimeTeam/greptimedb`                 | Rust columnar database                | Apache-2.0 | v1.3.1                | 2026-11-13 | Maintained |
|  [21]   | `parseablehq/parseable`                   | Rust over object storage              | AGPL-3.0   | v3.2.8                | 2026-11-28 | Maintained |
|  [22]   | `influxdata/influxdb`                     | Rust (InfluxDB 3)                     | Apache-2.0 | v3.12.3               | 2026-11-23 | Maintained |
|  [23]   | `metrico/gigapipe` (qryn)                 | Go over ClickHouse                    | AGPL-3.0   | v5.6.3                | 2026-11-24 | Maintained |
|  [24]   | `jaegertracing/jaeger`                    | Collector-based Go binary             | Apache-2.0 | v2.23.0               | 2026-11-05 | Maintained |
|  [25]   | `openzipkin/zipkin`                       | Java server                           | Apache-2.0 | 3.6.1                 | 2026-04-08 | Maintained |
|  [26]   | `apache/skywalking`                       | Java APM                              | Apache-2.0 | v11.1.0               | 2026-11-06 | Maintained |
|  [27]   | `coroot/coroot`                           | Go APM over ClickHouse and Prometheus | Apache-2.0 | v1.29.4               | 2026-11-18 | Maintained |
|  [28]   | `netdata/netdata`                         | Per-node agent                        | GPL-3.0    | v2.13.0               | 2026-11-19 | Maintained |
|  [29]   | `parca-dev/parca`                         | Profiles store                        | Apache-2.0 | v0.30.0               | 2026-11-06 | Maintained |
|  [30]   | `OneUptime/oneuptime`                     | TypeScript over ClickHouse            | Open core  | 18.0.0                | 2026-11-29 | Maintained |
|  [31]   | `highlight/highlight`                     | Go and TypeScript over ClickHouse     | Open core  | docker-v0.5.6         | 2025-08-08 | Dead       |
|  [32]   | `perses/perses`                           | Go server, CUE schemas, Go SDK        | Apache-2.0 | v0.55.1               | 2026-11-02 | Maintained |
|  [33]   | `microsoft/aspire` (dashboard)            | .NET server, standalone image         | MIT        | v17.0.0               | 2026-11-18 | Maintained |
|  [34]   | `CtrlSpice/otel-desktop-viewer`           | Local OTLP viewer                     | Apache-2.0 | v0.8.3                | 2026-11-30 | Maintained |
|  [35]   | `ymtdzzz/otel-tui`                        | Terminal OTLP viewer                  | Apache-2.0 | v0.7.6                | 2026-11-21 | Maintained |

- Quickwit joined Datadog in January 2025, relicensed to Apache-2.0, and published v0.9.0 in July 2026 as its first numbered release since mid-2024 (section 08 rows [03] and [04])
- Highlight's hosted services ended on 2026-02-28 under LaunchDarkly, and no self-hosted release followed docker-v0.5.6 (section 08 row [05])
- HyperDX's repository answers at `ClickHouse/ClickStack`, and Aspire's at `microsoft/aspire`
- ClickHouse's newest published release on 2026-11-29 was a 26.9 backport; `observation.md` read v26.11.1.2942-stable on 2026-11-24

### [02.2]-[DESIGN]

| [INDEX] | [MECHANISM]                                                                       | [WORTH_MINING]                                                                                      | [AS_IS] |
| :-----: | :-------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------- | :-----: |
|  [01]   | Merge-tree time series, PromQL superset, OTLP ingest, vmalert as evaluator        | `app/vmalert/rule/alerting.go`, `app/vmalert/rule/group.go`, `app/vmalert/replay.go`                |   Yes   |
|  [02]   | Log streams by field set, LogsQL, live tail, byte-capped retention                | Stream and retention flags, paths unresolved                                                        |   Yes   |
|  [03]   | Spans as VictoriaLogs records, Jaeger and Tempo query APIs                        | Jaeger API served over a log store                                                                  |   Yes   |
|  [04]   | Grafana datasource for LogsQL                                                     | None                                                                                                |  Part   |
|  [05]   | TSDB with head and blocks, rule manager, native OTLP ingest                       | Rule state, `for`, and `keep_firing_for`: `rules/manager.go`, `rules/alerting.go`, `rules/group.go` |   No    |
|  [06]   | Sidecar and store gateway over blocks in object storage                           | Cluster form of metrics, phase [11]                                                                 |   No    |
|  [07]   | Horizontally sharded Prometheus                                                   | Superseded by [08] for the same design                                                              |   No    |
|  [08]   | Sharded ingesters over object storage, OTLP with promotion lists                  | Grafana Cloud's store: `pkg/util/validation/limits.go` options a hosted form sets                   |  Part   |
|  [09]   | Label index and compressed chunks in object storage, LogQL                        | Ruler `pkg/ruler/`, log patterns `pkg/pattern`                                                      |  Part   |
|  [10]   | Traces as Parquet blocks in object storage, TraceQL                               | Hosted form's trace store                                                                           |  Part   |
|  [11]   | Profiles in object storage                                                        | None: profiles leave the form                                                                       |   No    |
|  [12]   | Panels over datasources, provisioning files, HTTP API, Git Sync                   | Provisioning formats and the dashboard HTTP API                                                     |   Yes   |
|  [13]   | Every LGTM member in one image                                                    | None: measured at 1.2 GiB idle in `observation.md`                                                  |   No    |
|  [14]   | One query builder over ClickHouse tables for all signals, its own Alertmanager    | `pkg/querybuilder`, `pkg/alertmanager`                                                              |   No    |
|  [15]   | Rust ingest into Parquet on object storage, DataFusion queries                    | `src/compaction`, `src/db`                                                                          |   No    |
|  [16]   | Schema-on-ClickHouse for all signals, session replay, search syntax               | Its ClickHouse table layout for OTLP                                                                |   No    |
|  [17]   | Columnar analytical server                                                        | Analytical category, outside telemetry                                                              |   No    |
|  [18]   | ClickHouse spans and metrics, PostgreSQL metadata                                 | None beyond [16]                                                                                    |   No    |
|  [19]   | Tantivy splits searched in object storage                                         | Split format, a design for logs kept in a bucket                                                    |   No    |
|  [20]   | One columnar engine over object storage for metrics, logs, traces; PromQL and SQL | `src/metric-engine`, `src/mito2`, `src/promql`, `src/log-query`, `src/pipeline`                     |   No    |
|  [21]   | Logs into Parquet on object storage, SQL                                          | Ingest into Parquet, paths unresolved                                                               |   No    |
|  [22]   | Arrow, DataFusion, Parquet engine for metrics and events                          | Design of [20] in another vendor's hands                                                            |   No    |
|  [23]   | Loki, Prometheus, and Tempo APIs over ClickHouse                                  | None                                                                                                |   No    |
|  [24]   | Collector distribution with storage extensions                                    | Collector-based server, a design for a single trace store binary                                    |   No    |
|  [25]   | Trace server                                                                      | None                                                                                                |   No    |
|  [26]   | Agents and an OAP server                                                          | None                                                                                                |   No    |
|  [27]   | eBPF APM that derives service maps and inspections                                | Built-in inspections per member, paths unresolved                                                   |   No    |
|  [28]   | Per-node agent, per-second metrics, anomaly models                                | None                                                                                                |   No    |
|  [29]   | Profiles                                                                          | None                                                                                                |   No    |
|  [30]   | Monitors, status page, incidents, on-call, logs, APM in one product               | Covered in section 04                                                                               |   No    |
|  [31]   | Error, session, log, trace product                                                | None                                                                                                |   No    |
|  [32]   | Dashboards as code with CUE schemas and Go SDK, Prometheus, Tempo, Loki reads     | Covered in section 03                                                                               |   No    |
|  [33]   | In-memory OTLP store with a resource model and a web viewer                       | `src/Aspire.Dashboard/Otlp/Model`, `OtlpTraceService.cs`, `OtlpLogsService.cs`                      |   No    |
|  [34]   | In-memory OTLP trace viewer                                                       | None beyond [33]                                                                                    |   No    |
|  [35]   | Terminal OTLP viewer                                                              | Terminal reading of traces, a model for `zirbana logs`                                              |   No    |

### [02.3]-[CATEGORY]

Strongest peer: VictoriaMetrics, VictoriaLogs, and VictoriaTraces with vmalert, chosen and measured in `observation.md`, idling together at a tenth of one ClickHouse's memory; GreptimeDB is the strongest Rust store holding metrics, logs, and traces in one engine.

Route: the Victoria stores, vmalert, Alertmanager, and Grafana run as themselves; the read plane of `observation.md` section 05.7 is Zirbana's own, and Mimir, Loki, and Tempo are reached only as Grafana Cloud's hosted form.

Best ideas to take:
- Rule replay over history before a rule is trusted (vmalert `replay.go`), a check `plan` could run on each derived and stated rule
- `keep_firing_for` and rule state restore (Prometheus `rules/alerting.go`, vmalert over remote read)
- One query model over every signal (SigNoz `querybuilder`, GreptimeDB's PromQL and SQL over one engine), the shape of the observation interface
- Log patterns grouped by template (Loki `pkg/pattern`), a reading capability no form of `observation.md` holds
- In-memory OTLP model keyed by resource (Aspire `Otlp/Model`), a form for `local` that `observation.md` refused for its lack of PromQL and LogsQL

What every peer lacks:
- No store is told what a backend holds: every one waits for data and lets a person write its dashboards, where Zirbana derives both
- No store bounds one tenant of a shared store by disk the way a backend's apps need it, so `observation.md` gives the instance a loop filesystem of its own
- All-in-one products (SigNoz, ClickStack, OpenObserve, OneUptime) take ClickHouse or one process for every signal, idling at 1 to 1.4 GiB where measured

Paths a deep-mining pass reads:
- `VictoriaMetrics/VictoriaMetrics`: `app/vmalert/rule/`, `app/vmalert/replay.go`, `app/vmalert/notifier/`
- `prometheus/prometheus`: `rules/`
- `GreptimeTeam/greptimedb`: `src/metric-engine`, `src/promql`, `src/log-query`
- `SigNoz/signoz`: `pkg/querybuilder`
- `grafana/loki`: `pkg/pattern`, `pkg/ruler/`
- `microsoft/aspire`: `src/Aspire.Dashboard/Otlp/`

What no peer covers, Zirbana's to build: the store filesystem per instance with shares, derived retention, the move of an instance by one `place` row, and one observation interface implemented per form.

Built code and phases it reshapes: no store code is built; phase [O] slice O1 instance stands on the Victoria stores, and a Rust store (GreptimeDB) is a member a later phase could weigh against the Victoria processes.

## [03]-[DASHBOARDS_AND_ALERTS]

### [03.1]-[INVENTORY]

| [INDEX] | [REPOSITORY]                              | [FORM]                                        | [LICENSE]    | [RELEASE]        | [DATE]     | [ACTIVITY]  |
| :-----: | :---------------------------------------- | :-------------------------------------------- | :----------- | :--------------- | :--------- | :---------- |
|  [01]   | `grafana/grafana-foundation-sdk`          | Builders in Go, TypeScript, Python, PHP, Java | Apache-2.0   | Branches, no tag | 2026-11-30 | Maintained  |
|  [02]   | `grafana/cog`                             | Go code generator                             | Apache-2.0   | v0.2.4           | 2026-10-29 | Maintained  |
|  [03]   | `grafana/grafonnet`                       | Jsonnet library                               | Apache-2.0   | None             | 2026-11-17 | Maintained  |
|  [04]   | `grafana-cold-storage/grizzly`            | Go CLI                                        | Apache-2.0   | v0.7.1           | 2025-01-22 | Archived    |
|  [05]   | `grafana/grafana-operator`                | Kubernetes operator                           | Apache-2.0   | v5.26.0          | 2026-11-16 | Maintained  |
|  [06]   | `grafana/terraform-provider-grafana`      | Terraform provider                            | MPL-2.0      | v4.55.0          | 2026-11-13 | Maintained  |
|  [07]   | `perses/perses`                           | CUE schemas, Go SDK, CLI                      | Apache-2.0   | v0.55.1          | 2026-11-02 | Maintained  |
|  [08]   | `perses/community-mixins`                 | Go dashboards and rules                       | Apache-2.0   | None             | 2026-11-27 | Maintained  |
|  [09]   | `prometheus/alertmanager`                 | Go binary, image                              | Apache-2.0   | v0.35.1          | 2026-11-24 | Maintained  |
|  [10]   | `prometheus-operator/prometheus-operator` | Kubernetes operator, `PrometheusRule`         | Apache-2.0   | v0.95.2          | 2026-11-12 | Maintained  |
|  [11]   | `prometheus-operator/kube-prometheus`     | Jsonnet mixins                                | Apache-2.0   | v0.19.0          | 2026-09-24 | Maintained  |
|  [12]   | `monitoring-mixins/mixtool`               | Go CLI for mixins                             | Apache-2.0   | None             | 2026-11-23 | Maintained  |
|  [13]   | `cloudflare/pint`                         | Go rule linter                                | Apache-2.0   | v0.90.0          | 2026-11-11 | Maintained  |
|  [14]   | `slok/sloth`                              | Go SLO rule generator                         | Apache-2.0   | v0.16.0          | 2026-04-04 | Maintained  |
|  [15]   | `prometheus-community/pyrra`              | Go SLO operator and UI                        | Apache-2.0   | v0.10.2          | 2026-09-18 | Maintained  |
|  [16]   | `OpenSLO/OpenSLO`                         | Specification                                 | Apache-2.0   | None             | 2026-11-17 | Maintained  |
|  [17]   | `OpenSLO/oslo`                            | Go CLI                                        | Apache-2.0   | v0.13.0          | 2025-06-29 | Maintenance |
|  [18]   | `google/slo-generator`                    | Python                                        | Apache-2.0   | v2.6.0           | 2024-02-19 | Maintenance |
|  [19]   | `keephq/keep`                             | Python alert platform                         | Open core    | v0.55.0          | 2026-11-03 | Maintained  |
|  [20]   | `target/goalert`                          | Go on-call service                            | Apache-2.0   | v0.35.0          | 2026-09-21 | Maintained  |
|  [21]   | `grafana-cold-storage/oncall`             | Python on-call service                        | AGPL-3.0     | v1.16.11         | 2026-02-11 | Archived    |
|  [22]   | `prymitive/karma`                         | Alertmanager dashboard                        | Apache-2.0   | v0.134           | 2026-10-22 | Maintained  |
|  [23]   | `binwiederhier/ntfy`                      | Go push server                                | Apache-2.0   | v2.38.3          | 2026-11-27 | Maintained  |
|  [24]   | `caronc/apprise`                          | Python notification library                   | BSD-2-Clause | v2.3.0           | 2026-11-20 | Maintained  |

- Grafana moved Grizzly and OnCall OSS to its `grafana-cold-storage` organization, both archived, OnCall on 2026-03-24
- Pyrra moved under `prometheus-community`
- Grafana Foundation SDK publishes from `release-v2` and similar branches with no GitHub release; cog generates it from Grafana's schemas and holds no Rust target in its README

### [03.2]-[DESIGN]

| [INDEX] | [MECHANISM]                                                                   | [WORTH_MINING]                                                                                  | [AS_IS] |
| :-----: | :---------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------- | :-----: |
|  [01]   | Builders per language generated from Grafana's dashboard and alerting schemas | `.cog/config.yaml`, `.cog/resources/alerting/builder-transforms/`                               |   No    |
|  [02]   | Schema-to-builder generator with per-language transforms                      | Same shape as Zirbana's generated builders; its transform model                                 |   No    |
|  [03]   | Jsonnet dashboards generated from schemas                                     | None beyond [01]                                                                                |   No    |
|  [04]   | Jsonnet dashboards pushed to Grafana's API                                    | None                                                                                            |   No    |
|  [05]   | CRDs reconciled into Grafana's API                                            | Its API call order for folders, datasources, dashboards                                         |   No    |
|  [06]   | Terraform resources over Grafana's API                                        | Dashboard and alerting resources: the calls a hosted form makes                                 |   No    |
|  [07]   | Dashboards as typed CUE and Go values, validated by schema                    | `go-sdk/dashboard`, `go-sdk/panel`, `cue/model`, `cue/dac-utils`                                |   No    |
|  [08]   | Dashboards and rules per subject written once                                 | Per-member dashboards and rules, the set a catalog member brings                                |   No    |
|  [09]   | Routing tree, grouping, inhibition, silences, notification log                | `dispatch/route.go`, `dispatch/dispatch.go`, `inhibit/inhibit.go`, `silence/`, `nflog/nflog.go` |   Yes   |
|  [10]   | Rule CRDs selected into Prometheus                                            | None                                                                                            |   No    |
|  [11]   | Mixins of dashboards and rules per subject                                    | Kubernetes rules, a source of derived rules for phase [11]                                      |   No    |
|  [12]   | Lints and renders mixins                                                      | None                                                                                            |   No    |
|  [13]   | Rule checks against a live Prometheus: absent series, `for`, comparisons      | `internal/checks/alerts_absent.go`, `alerts_for.go`, `alerts_comparison.go`                     |   No    |
|  [14]   | SLO spec to recording rules and multi-window multi-burn-rate alerts           | `pkg/prometheus/alertwindows/v1/v1.go`, `internal/alert`                                        |   No    |
|  [15]   | SLO object to recording and alerting rules, a budget UI                       | `slo/rules.go`, `slo/promql.go`                                                                 |   No    |
|  [16]   | Vendor-neutral SLO, SLI, and alert policy documents                           | Field names of an SLO value                                                                     |   No    |
|  [17]   | OpenSLO validation and conversion                                             | None                                                                                            |   No    |
|  [18]   | SLO computation from backends                                                 | None                                                                                            |   No    |
|  [19]   | Alerts from many sources deduplicated, correlated, run through workflows      | `keep/rulesengine`, `keep/workflowmanager`                                                      |   No    |
|  [20]   | Schedules, rotations, escalation policies, acknowledgment                     | `escalation/`, `schedule/`, `notification/`                                                     |   No    |
|  [21]   | On-call service                                                               | None                                                                                            |   No    |
|  [22]   | Grouped read view of Alertmanager                                             | None                                                                                            |   No    |
|  [23]   | Push to phones over HTTP topics                                               | Self-hosted page destination beside PagerDuty                                                   |   No    |
|  [24]   | One URL scheme per notification service                                       | None                                                                                            |   No    |

### [03.3]-[CATEGORY]

Strongest peer: Alertmanager for routing, grouping, inhibition, and silences, run as itself; Sloth for rules generated from a declared objective.

Route: Alertmanager and vmalert run as themselves; conditions, derived rules, rendering to PromQL, dashboards, and the relay's issues are Zirbana's own.

Best ideas to take:
- Multi-window multi-burn-rate alerts from one objective (Sloth `alertwindows`, Pyrra `slo/rules.go`), the form the developer platform's SLO-watched rollouts ask for and `observation.md` section 05.4 lacks
- Live checks of each rule against the store before it is applied: a rule over a series that never existed is refused (pint `alerts_absent.go`)
- Builders per language generated from one schema with per-language transforms (cog), which Zirbana's builder generator already does and can compare against
- Typed dashboards validated by schema before they reach the viewer (Perses), in place of provisioned JSON no check reads
- Notification log that keeps a repeat from notifying twice across a restart (Alertmanager `nflog`), the question of trial [U20]
- Escalation policies and schedules (GoAlert), the step past one `oncall` receiver

What every peer lacks:
- Every peer takes a rule or a dashboard a person writes; none derives one from what a backend declares
- No peer gives an app a condition in its own instrument's names, rendered for each store's naming
- No peer turns an alert into a code host issue with silence on close, which the relay builds

Paths a deep-mining pass reads:
- `prometheus/alertmanager`: `dispatch/`, `inhibit/`, `silence/`, `nflog/`, `notify/`
- `slok/sloth`: `pkg/prometheus/alertwindows/v1/v1.go`, `internal/alert`
- `prometheus-community/pyrra`: `slo/`
- `cloudflare/pint`: `internal/checks/`
- `grafana/cog` and `grafana/grafana-foundation-sdk`: `.cog/`
- `perses/perses`: `go-sdk/`, `cue/model`
- `target/goalert`: `escalation/`, `schedule/`

What no peer covers, Zirbana's to build: the condition set of `observation.md` section 05.4, its derived rules and dashboards, one rule file over every form, and alerts as issues through the relay.

Built code and phases it reshapes: none built; phase [O] slices O2 rules and O3 alerts stand, and an SLO condition beside `count`, `ratio`, `percentile`, `current`, and `absent` is a candidate the owner rules on.

## [04]-[UPTIME_AND_PROBES]

### [04.1]-[INVENTORY]

| [INDEX] | [REPOSITORY]                                                           | [FORM]                            | [LICENSE]    | [RELEASE] | [DATE]     | [ACTIVITY]  |
| :-----: | :--------------------------------------------------------------------- | :-------------------------------- | :----------- | :-------- | :--------- | :---------- |
|  [01]   | `TwiN/gatus`                                                           | Go binary, image                  | Apache-2.0   | v5.38.0   | 2026-10-28 | Maintained  |
|  [02]   | `louislam/uptime-kuma`                                                 | Node service, image               | MIT          | 2.5.12    | 2026-11-17 | Maintained  |
|  [03]   | `prometheus/blackbox_exporter`                                         | Go exporter                       | Apache-2.0   | v0.29.1   | 2026-10-21 | Maintained  |
|  [04]   | `open-telemetry/opentelemetry-collector-contrib` (`httpcheckreceiver`) | Collector receiver                | Apache-2.0   | v0.166.0  | 2026-11-24 | Maintained  |
|  [05]   | `checkly/checkly-cli`                                                  | TypeScript CLI, hosted service    | Apache-2.0   | 10.5.0    | 2026-11-26 | Maintained  |
|  [06]   | `openstatusHQ/openstatus`                                              | TypeScript and Go services        | AGPL-3.0     | None      | 2026-11-29 | Maintained  |
|  [07]   | `upptime/upptime`                                                      | GitHub Actions template           | MIT          | v2.0.0    | 2020-10-13 | Maintained  |
|  [08]   | `OneUptime/oneuptime`                                                  | TypeScript platform               | Open core    | 18.0.0    | 2026-11-29 | Maintained  |
|  [09]   | `healthchecks/healthchecks`                                            | Django service                    | BSD-3-Clause | v5.0.3    | 2026-10-27 | Maintained  |
|  [10]   | `grafana/synthetic-monitoring-agent`                                   | Go agent for Grafana Cloud        | Apache-2.0   | v0.71.1   | 2026-11-23 | Maintained  |
|  [11]   | `grafana/k6`                                                           | Go load and browser checks        | AGPL-3.0     | v2.4.0    | 2026-11-12 | Maintained  |
|  [12]   | `becoolme/openuptime`                                                  | Cloudflare Workers and PostgreSQL | MIT          | v0.1.8    | 2026-11-18 | Maintained  |
|  [13]   | `rajnandan1/kener`                                                     | SvelteKit status page             | MIT          | v4.2.2    | 2026-11-19 | Maintained  |
|  [14]   | `valeriansaliou/vigil`                                                 | Rust status page and probes       | MPL-2.0      | v1.29.0   | 2026-03-26 | Maintained  |
|  [15]   | `cachethq/cachet`                                                      | PHP status page                   | Unstated     | v2.4.1    | 2023-11-07 | Maintenance |
|  [16]   | `cstate/cstate`                                                        | Hugo static status page           | MIT          | 6.0.2     | 2026-10-15 | Maintained  |

- Upptime's template publishes no release since 2020 and its repository took a push on 2026-11-29, so its form lives in its workflow templates
- Hosted probes of Better Stack and UptimeRobot were not read for this file

### [04.2]-[DESIGN]

| [INDEX] | [MECHANISM]                                                                    | [WORTH_MINING]                                                                                    | [AS_IS] |
| :-----: | :----------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------ | :-----: |
|  [01]   | Endpoints in configuration with a condition language, alert providers, suites  | `config/endpoint/condition.go`, `alerting/provider/github` (issue per alert), `watchdog/`         |   No    |
|  [02]   | Monitors configured in a web UI, stored in SQLite or MariaDB                   | `server/monitor-types`, `server/model/monitor.js`                                                 |   No    |
|  [03]   | One probe per scrape of `/probe` by module                                     | `prober/http.go`, `prober/tls.go`, `prober/dns.go`                                                |   No    |
|  [04]   | HTTP checks and certificate expiry as metrics from inside each machine         | `receiver/httpcheckreceiver`                                                                      |   Yes   |
|  [05]   | Checks as TypeScript, Playwright and API checks run from global locations      | Monitoring as code in one language beside the app                                                 |   No    |
|  [06]   | Go checker per region, status page, incidents, notifications                   | `apps/checker`, `apps/private-location`, `packages/notifications`, `packages/assertions`          |   No    |
|  [07]   | Scheduled Actions probe each URL, commit results to Git, open and close issues | Its workflow templates: an issue per outage from a scheduled job, as Zirbana's outside probe does |   No    |
|  [08]   | Monitors, status pages, incidents, on-call in one product                      | Status page and incident model                                                                    |   No    |
|  [09]   | Dead man's switch: a check fails when its ping stops past a grace period       | `hc/api/models.py` state machine of periods and grace                                             |   No    |
|  [10]   | Grafana Cloud probe agent                                                      | Hosted form's probes                                                                              |   No    |
|  [11]   | Scripted HTTP and browser checks                                               | None                                                                                              |   No    |
|  [12]   | Probes in Cloudflare Workers with PostgreSQL state                             | Workers probe form beside decision [587]'s, paths unresolved                                      |   No    |
|  [13]   | Status page with monitors                                                      | Public status page                                                                                |   No    |
|  [14]   | Rust probes and a status page from one configuration                           | Probe and page in one Rust binary                                                                 |   No    |
|  [15]   | Status page                                                                    | None                                                                                              |   No    |
|  [16]   | Static status page from Markdown incidents                                     | Status page as files published with no server                                                     |   No    |

### [04.3]-[CATEGORY]

Strongest peer: Gatus, whose endpoints, conditions, GitHub-issue alerts, and suites in one configuration come closest to probes as values of a definition; Upptime is the closest to Zirbana's outside probe on a code host's schedule.

Route: inside probes run as the Collector's `http_check`; the outside probe, its state, and its issues are Zirbana's own (decision [587] of `DESIGN.md`).

Best ideas to take:
- Conditions over status, body, certificate, and response time in one expression per endpoint (Gatus `condition.go`), richer than a status code
- Dead man's switch with a grace period (Healthchecks), which the Watchdog heartbeat and every schedule of background work can take
- Results committed per check as history with no store (Upptime), a form for a backend with no telemetry machine yet
- Static status page published as files (cState), the unserved public status page of `observation.md` section 05.8 row [10]
- Per-region checkers with agreement before an outage is declared (OpenStatus), so one location's fault is no outage

What every peer lacks:
- No probe list derives from the routes a backend declares; each takes a hand-written list or a UI
- No peer bounds its checks by a host's free plan limits (Cloudflare's subrequests and triggers, Actions minutes), which `observation.md` section 05.6 does

Paths a deep-mining pass reads:
- `TwiN/gatus`: `config/endpoint/`, `alerting/provider/github`, `watchdog/`
- `healthchecks/healthchecks`: `hc/api/models.py`
- `openstatusHQ/openstatus`: `apps/checker`, `packages/assertions`
- `upptime/upptime`: its workflow templates
- `prometheus/blackbox_exporter`: `prober/`

What no peer covers, Zirbana's to build: probes derived from routes, inside and outside, their issues through the GitHub App, and a public status page, which `observation.md` leaves unserved.

Built code and phases it reshapes: none built; phase [O] slice O3 probes and errors stands, and a status page and heartbeat checks of schedules are candidates the owner rules on.

## [05]-[ERROR_TRACKING]

### [05.1]-[INVENTORY]

| [INDEX] | [REPOSITORY]                           | [FORM]                                | [LICENSE]          | [RELEASE]                       | [DATE]     | [ACTIVITY] |
| :-----: | :------------------------------------- | :------------------------------------ | :----------------- | :------------------------------ | :--------- | :--------- |
|  [01]   | `getsentry/sentry`                     | Python and Rust services              | FSL-1.1-Apache-2.0 | 26.11.0                         | 2026-11-15 | Maintained |
|  [02]   | `getsentry/self-hosted`                | Compose installer                     | FSL-1.1-Apache-2.0 | 26.11.0                         | 2026-11-18 | Maintained |
|  [03]   | `getsentry/sentry-rust`                | Rust SDK crates                       | MIT                | 0.49.6                          | 2026-11-16 | Maintained |
|  [04]   | `getsentry/spotlight`                  | Local development viewer              | Apache-2.0         | `@spotlightjs/spotlight@4.12.1` | 2026-10-26 | Maintained |
|  [05]   | `glitchtip/glitchtip-backend` (GitLab) | Django, PostgreSQL, Valkey            | MIT                | v7.0.0                          | 2026-11-09 | Maintained |
|  [06]   | `bugsink/bugsink`                      | Django, one process                   | Open core          | 2.7.1                           | 2026-11-26 | Maintained |
|  [07]   | `rustrak/rustrak`                      | Rust server over PostgreSQL           | AGPL-3.0           | v0.35.0                         | 2026-11-27 | Maintained |
|  [08]   | `franzos/stackpit`                     | Rust binary over SQLite               | MIT                | v0.4.19                         | 2026-11-13 | Maintained |
|  [09]   | `codecoradev/trapfall`                 | Rust binary over SQLite or PostgreSQL | Apache-2.0         | v0.3.0                          | 2026-09-03 | Archived   |
|  [10]   | `exceptionless/Exceptionless`          | .NET service                          | Apache-2.0         | v8.10.1                         | 2026-11-11 | Maintained |
|  [11]   | `errbit/errbit`                        | Ruby, Airbrake API                    | MIT                | v0.11.7                         | 2026-11-24 | Maintained |
|  [12]   | `PostHog/posthog`                      | Python and TypeScript product suite   | Open core          | Continuous                      | 2026-11-30 | Maintained |
|  [13]   | `grafana/faro-web-sdk`                 | Browser SDK                           | Apache-2.0         | v2.15.0                         | 2026-11-23 | Maintained |
|  [14]   | `highlight/highlight`                  | Error and session product             | Open core          | docker-v0.5.6                   | 2025-08-08 | Dead       |

- `observation.md` read Bugsink 2.6.3 under PolyForm Shield on 2026-11-25; its license file now states portions under separate licenses
- Sentry self-hosted refuses to install under 14,000 MB and 4 CPUs, and under 7,000 MB with errors alone, as `observation.md` section 04.4 holds
- Rustrak, Stackpit, and TrapFall are Rust servers taking Sentry's envelope from any Sentry SDK (section 08 rows [07] to [09])

### [05.2]-[DESIGN]

| [INDEX] | [MECHANISM]                                                                        | [WORTH_MINING]                                                                                       | [AS_IS] |
| :-----: | :--------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------- | :-----: |
|  [01]   | Envelopes from SDKs, grouping by stack strategies, enhancement rules, fingerprints | `src/sentry/grouping/strategies`, `enhancer`, `fingerprinting`, `parameterization.py`, `variants.py` |   No    |
|  [02]   | Forty-odd containers under Compose                                                 | None                                                                                                 |   No    |
|  [03]   | Rust SDK over `tracing` and panics                                                 | Panic capture with frames, a source of Rust app exceptions                                           |   No    |
|  [04]   | Sidecar showing a developer's own errors and traces                                | Reading of exceptions on `local`                                                                     |   No    |
|  [05]   | Sentry SDK compatible ingest into PostgreSQL                                       | Grouping and its Celery jobs, paths unresolved                                                       |   No    |
|  [06]   | Sentry ingest digested in one process, issues per grouping                         | `ingest/digestion.py`, `ingest/event_counter.py`, `alerts/models.py`                                 |   No    |
|  [07]   | Sentry ingest into PostgreSQL with Sentry's grouping rebuilt in Rust               | `apps/server/src/digest/processors/event.rs`, `apps/server/migrations/postgres/*groupings*`          |   No    |
|  [08]   | Sentry ingest into SQLite, one binary                                              | Ingest and browse in one Rust binary, paths unresolved                                               |   No    |
|  [09]   | Sentry ingest, blake3 fingerprints, alert webhooks with cooldown                   | None: archived                                                                                       |   No    |
|  [10]   | Event stacks, deduplication, its own SDKs                                          | None                                                                                                 |   No    |
|  [11]   | Airbrake notices grouped                                                           | None                                                                                                 |   No    |
|  [12]   | Error tracking inside product analytics                                            | None                                                                                                 |   No    |
|  [13]   | Browser errors and web vitals as OTLP or Faro protocol                             | Browser exceptions reaching the Collector, a route for a web app's client                            |   No    |
|  [14]   | Errors and sessions over ClickHouse                                                | None                                                                                                 |   No    |

### [05.3]-[CATEGORY]

Strongest peer: Sentry's grouping, mined for its strategies, and Rustrak, which rebuilds that grouping in Rust over PostgreSQL.

Route: no error tracker runs; Zirbana keeps errors over OTel as `observation.md` section 05.5 holds (a group hash written by `transform`, counted by `count`, issues through the relay) and mines Sentry and Rustrak for grouping.

Best ideas to take:
- Grouping by stack with in-app frame rules and parameterization of messages (Sentry `strategies`, `enhancer`, `parameterization.py`), past Zirbana's top frame of app code alone
- Variants of one event's group hash kept side by side, so a change of grouping keeps old issues (Sentry `variants.py`)
- Sentry's grouping rebuilt in Rust and kept at parity by its own tests (Rustrak `digest/processors/event.rs`)
- Digestion apart from ingest, so a flood of one fault costs a counter and not a store (Bugsink `digestion.py`, `event_counter.py`)
- Panic capture of a Rust app (`sentry-rust`), the one base the OpenTelemetry layers leave without exceptions

What every peer lacks:
- Every tracker takes its own envelope and a DSN per app, a second protocol beside OTLP that `BRIEF.md` refuses
- None takes OTLP exception records as its source; Sentry's OTLP ingest takes traces and logs and makes no issue of them
- None opens its issues in the code host the backend already uses

Paths a deep-mining pass reads:
- `getsentry/sentry`: `src/sentry/grouping/`
- `rustrak/rustrak`: `apps/server/src/digest/`, its grouping migrations
- `bugsink/bugsink`: `ingest/`, `alerts/`
- `getsentry/sentry-rust`: its panic integration

What no peer covers, Zirbana's to build: grouping of OTLP exception records across replicas, recurrence from a counter, and issues through the relay, all of `observation.md` section 05.5.

Built code and phases it reshapes: none built; phase [O] slice O3 probes and errors stands, and its grouping hash takes Sentry's in-app rules and parameterization once mined.

## [06]-[CI_AND_DELIVERY]

### [06.1]-[INVENTORY]

| [INDEX] | [REPOSITORY]                            | [FORM]                              | [LICENSE]     | [RELEASE]                   | [DATE]     | [ACTIVITY]  |
| :-----: | :-------------------------------------- | :---------------------------------- | :------------ | :-------------------------- | :--------- | :---------- |
|  [01]   | `rhysd/actionlint`                      | Go linter                           | MIT           | v1.7.12                     | 2026-03-30 | Maintained  |
|  [02]   | `zizmorcore/zizmor`                     | Rust auditor and crates             | MIT           | v1.33.1                     | 2026-11-22 | Maintained  |
|  [03]   | `actions/languageservices`              | TypeScript workflow parser          | MIT           | release-v0.3.62             | 2026-11-23 | Maintained  |
|  [04]   | `tailcallhq/gh-workflow`                | Rust workflow builder               | Apache-2.0    | v0.9.0                      | 2026-07-22 | Maintained  |
|  [05]   | `emmanuelnk/github-actions-workflow-ts` | TypeScript workflow builder         | MIT           | v2.6.1                      | 2026-09-08 | Maintained  |
|  [06]   | `typesafegithub/github-workflows-kt`    | Kotlin workflow builder             | Apache-2.0    | v4.0.0                      | 2026-07-03 | Maintained  |
|  [07]   | `dsherret/gagen`                        | TypeScript workflow builder         | MIT           | 0.9.0                       | 2026-11-18 | Maintained  |
|  [08]   | `notJoon/gaji`                          | Rust CLI, TypeScript workflows      | MIT           | None                        | 2026-02-15 | Maintenance |
|  [09]   | `suzuki-shunsuke/pinact`                | Go action pinner                    | MIT           | v5.0.2                      | 2026-10-25 | Maintained  |
|  [10]   | `nektos/act`                            | Go local workflow runner            | MIT           | v0.2.99                     | 2026-11-28 | Maintained  |
|  [11]   | `dagger/dagger`                         | Go engine, generated SDKs           | Apache-2.0    | v0.21.12                    | 2026-11-17 | Maintained  |
|  [12]   | `actions/runner`                        | C# runner                           | MIT           | v2.338.2                    | 2026-10-26 | Maintained  |
|  [13]   | `actions/actions-runner-controller`     | Kubernetes runner scale sets        | Apache-2.0    | gha-runner-scale-set-0.15.1 | 2026-10-23 | Maintained  |
|  [14]   | `runs-on/runs-on`                       | Ephemeral runners on AWS            | MIT           | v3.7.0                      | 2026-11-27 | Maintained  |
|  [15]   | `ubicloud/ubicloud`                     | Cloud with hosted runners           | AGPL-3.0      | Continuous                  | 2026-11-29 | Maintained  |
|  [16]   | `forgejo/forgejo` (Codeberg)            | Code host with Actions              | Unresolved    | v13.2.2                     | 2026-11-19 | Maintained  |
|  [17]   | `forgejo/runner` (code.forgejo.org)     | Go runner                           | Unresolved    | v17.0.2                     | 2026-11-18 | Maintained  |
|  [18]   | `woodpecker-ci/woodpecker`              | Go CI server and agents             | Apache-2.0    | v3.21.0                     | 2026-11-25 | Maintained  |
|  [19]   | `argoproj/argo-cd`                      | Kubernetes controller               | Apache-2.0    | v3.6.3                      | 2026-11-24 | Maintained  |
|  [20]   | `fluxcd/flux2`                          | Kubernetes controllers              | Apache-2.0    | v2.10.1                     | 2026-11-20 | Maintained  |
|  [21]   | `akuity/kargo`                          | Kubernetes promotion controller     | Apache-2.0    | v1.12.7                     | 2026-11-24 | Maintained  |
|  [22]   | `rancher/fleet`                         | Kubernetes fleet GitOps             | Apache-2.0    | v0.17.0                     | 2026-11-20 | Maintained  |
|  [23]   | `argoproj/argo-rollouts`                | Kubernetes progressive delivery     | Apache-2.0    | v1.10.2                     | 2026-11-04 | Maintained  |
|  [24]   | `fluxcd/flagger`                        | Kubernetes progressive delivery     | Apache-2.0    | v1.45.0                     | 2026-09-01 | Maintained  |
|  [25]   | `nlewo/comin`                           | Go pull agent for NixOS             | MIT           | v0.14.0                     | 2026-07-19 | Maintained  |
|  [26]   | `serokell/deploy-rs`                    | Rust Nix deployer                   | MPL-2.0       | v1.0.0                      | 2026-10-19 | Maintained  |
|  [27]   | `nix-community/colmena`                 | Rust Nix deployer                   | MIT           | v0.5.0                      | 2026-09-22 | Maintained  |
|  [28]   | `moghtech/komodo`                       | Rust core and periphery agents      | GPL-3.0       | v2.3.4                      | 2026-10-22 | Maintained  |
|  [29]   | `kimdre/doco-cd`                        | Go Compose GitOps agent             | Apache-2.0    | v0.138.0                    | 2026-11-26 | Maintained  |
|  [30]   | `basecamp/kamal`                        | Ruby CLI                            | MIT           | v2.12.0                     | 2026-06-18 | Maintained  |
|  [31]   | `basecamp/kamal-proxy`                  | Go proxy                            | MIT           | No GitHub release           | 2026-11-19 | Maintained  |
|  [32]   | `coollabsio/coolify`                    | PHP platform                        | Apache-2.0    | v4.7.10                     | 2026-11-28 | Maintained  |
|  [33]   | `Dokploy/dokploy`                       | TypeScript platform                 | Open core     | v0.31.4                     | 2026-11-17 | Maintained  |
|  [34]   | `psviderski/uncloud`                    | Go machines with a CRDT store       | Apache-2.0    | v0.22.0                     | 2026-11-06 | Maintained  |
|  [35]   | `containrrr/watchtower`                 | Go image updater                    | Apache-2.0    | v1.7.1                      | 2023-11-11 | Archived    |
|  [36]   | `loft-sh/vcluster`                      | Virtual Kubernetes clusters         | Apache-2.0    | v0.38.0                     | 2026-11-17 | Maintained  |
|  [37]   | `okteto/okteto`                         | Kubernetes development environments | Apache-2.0    | 3.25.0-beta.3               | 2026-11-05 | Maintained  |
|  [38]   | `UffizziCloud/uffizzi`                  | Preview environments                | Apache-2.0    | uffizzi-app-1.3.0           | 2023-11-13 | Dead        |
|  [39]   | `runatlantis/atlantis`                  | Go pull request server              | Apache-2.0    | v0.50.0                     | 2026-11-21 | Maintained  |
|  [40]   | `diggerhq/digger` (OpenTaco)            | Go orchestrator in existing CI      | MIT and `ee/` | v0.6.155                    | 2026-10-30 | Maintained  |
|  [41]   | `stategraph/stategraph` (was Terrateam) | OCaml server                        | MPL-2.0       | 3.2.46                      | 2026-11-27 | Maintained  |
|  [42]   | `terramate-io/terramate`                | Go orchestrator                     | MPL-2.0       | v0.17.4                     | 2026-11-09 | Maintained  |
|  [43]   | `terrakube-io/terrakube`                | Java platform                       | Apache-2.0    | 2.34.3                      | 2026-11-19 | Maintained  |
|  [44]   | `padok-team/burrito`                    | Kubernetes operator                 | Apache-2.0    | v0.15.0                     | 2026-10-23 | Maintained  |
|  [45]   | `flux-iac/tofu-controller`              | Flux controller                     | Apache-2.0    | v0.17.0                     | 2026-11-16 | Maintained  |
|  [46]   | `snyk/driftctl`                         | Go drift scanner                    | Apache-2.0    | v0.40.0                     | 2023-12-01 | Maintenance |
|  [47]   | `opentofu/opentofu`                     | Go binary                           | MPL-2.0       | v1.13.10                    | 2026-11-23 | Maintained  |
|  [48]   | `infracost/infracost`                   | Go CLI, pricing API                 | Apache-2.0    | v0.10.51                    | 2026-11-25 | Maintained  |
|  [49]   | `opencost/opencost`                     | Go Kubernetes cost service          | Apache-2.0    | v1.121.5                    | 2026-11-25 | Maintained  |
|  [50]   | `c3xdev/c3x`                            | Go CLI, self-hosted pricing API     | Apache-2.0    | v0.3.21                     | 2026-10-23 | Maintained  |
|  [51]   | `terrateamio/openinfraquote`            | OCaml CLI                           | MPL-2.0       | v1.10.0                     | 2025-04-14 | Archived    |
|  [52]   | `cycloidio/terracost`                   | Go library                          | MIT           | v0.5.1                      | 2023-03-08 | Maintenance |
|  [53]   | `mlabouardy/komiser`                    | Go inventory and cost               | ELv2          | v3.1.22                     | 2024-12-02 | Maintenance |
|  [54]   | `googleapis/release-please`             | TypeScript release pull requests    | Apache-2.0    | v17.11.2                    | 2026-08-24 | Maintained  |
|  [55]   | `release-plz/release-plz`               | Rust release pull requests          | Apache-2.0    | release-plz-v0.4.3          | 2026-11-02 | Maintained  |
|  [56]   | `axodotdev/cargo-dist`                  | Rust binary packaging               | Apache-2.0    | v0.34.0                     | 2026-11-02 | Maintained  |
|  [57]   | `goreleaser/goreleaser`                 | Go release tool                     | MIT           | v2.20.3                     | 2026-11-20 | Maintained  |
|  [58]   | `semantic-release/semantic-release`     | Node release tool                   | MIT           | v26.0.1                     | 2026-11-16 | Maintained  |
|  [59]   | `changesets/changesets`                 | Node versioning                     | MIT           | `@changesets/cli@3.1.0`     | 2026-11-27 | Maintained  |

- `terrateamio/terrateam` answers as `stategraph/stategraph`, and Digger calls itself OpenTaco, its `ee/` folder under a paid license (section 08 row [10])
- Infracost prices AWS, Azure, and Google alone, as `delivery.md` section 05.8 held at v0.10.50; OpenCost's request for Hetzner prices stands open as issue #3523 (section 08 row [11])
- Loopt, a workflow compiler for TypeScript, Python, Go, and Rust reported on 2026-11-09, has no repository a search found (section 08 row [12])
- GitLab CI was read in `delivery.md` section 05.1 and not again; Bunnyshell, Spacelift, and env0 are hosted and were not read

### [06.2]-[DESIGN]

| [INDEX] | [MECHANISM]                                                                        | [WORTH_MINING]                                                                                                                   | [AS_IS] |
| :-----: | :--------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------- | :-----: |
|  [01]   | Workflow parser with typed expressions, per-rule checks, known action inputs       | `expr_sema.go`, `expr_type.go`, `rule_job_needs.go`, `rule_permissions.go`, `popular_actions.go`                                 |   No    |
|  [02]   | Security audits over workflow models, serde models and an expression parser        | `crates/github-actions-models/src/`, `crates/github-actions-expressions/src/parser.rs`                                           |   No    |
|  [03]   | GitHub's own workflow parser and schema                                            | Read by the gate today (`DESIGN.md` section 24.2)                                                                                |  Part   |
|  [04]   | Typed workflow values in Rust serialized to YAML                                   | `crates/gh-workflow/src/event.rs`, `concurrency.rs`, `generate.rs`, `expression.rs`                                              |   No    |
|  [05]   | Typed workflow objects in TypeScript                                               | None beyond [04]                                                                                                                 |   No    |
|  [06]   | Kotlin scripts, action bindings generated from each `action.yml`                   | Bindings generated from an action's own inputs                                                                                   |   No    |
|  [07]   | Fluent builder that propagates step conditions                                     | Condition propagation, so a job skips setup it does not need                                                                     |   No    |
|  [08]   | Typed wrappers fetched from each `action.yml`                                      | None beyond [06]                                                                                                                 |   No    |
|  [09]   | Resolves each action tag to a commit and rewrites `uses:`                          | Tag-to-commit resolution, the work of `crates/catalog/src/actions.pin`                                                           |   No    |
|  [10]   | Runs workflow jobs in local containers                                             | Local run of the generated file, a test of `generate`                                                                            |   No    |
|  [11]   | One engine, one schema, SDKs generated per language, pipelines on BuildKit         | `cmd/codegen`, `cmd/engine`; the same form as Zirbana's engine (`ARCHITECTURE.md` row [01])                                      |   No    |
|  [12]   | Job runner registered to a repository                                              | Its registration and `--unattended --replace` flags                                                                              |   Yes   |
|  [13]   | Runner scale sets on Kubernetes                                                    | Runner form under `scheduling: 'cluster'`                                                                                        |  Part   |
|  [14]   | One EC2 runner per job from labels                                                 | Runner per job on a vendor's machine, a form for tried restores                                                                  |   No    |
|  [15]   | Hosted runners on its own cloud                                                    | None                                                                                                                             |   No    |
|  [16]   | Code host with Actions not compatible by design                                    | Its event and permission differences of `delivery.md` section 05.1                                                               |  Part   |
|  [17]   | Runner for [16]                                                                    | Same role as [12] on Forgejo                                                                                                     |   Yes   |
|  [18]   | YAML pipelines in containers, Forgejo and GitHub forges                            | None                                                                                                                             |   No    |
|  [19]   | Pull reconcile of Git manifests: sync waves, hooks, health, pull request generator | `controller/sync.go`, `controller/health.go`, `controller/hook.go`, `applicationset/generators/pull_request.go`, `gitops-engine` |   No    |
|  [20]   | Toolkit controllers for sources, Kustomize, Helm                                   | `pkg/manifestgen`, `pkg/bootstrap`; controllers sit in their own repositories                                                    |   No    |
|  [21]   | Freight promoted stage to stage with verification                                  | `pkg/controller/freight`, its promotion steps: staging's artifacts reaching production                                           |   No    |
|  [22]   | Bundles from Git targeted at many clusters                                         | None                                                                                                                             |   No    |
|  [23]   | Canary and blue-green steps gated by metric analysis runs                          | `analysis/analysis.go`, `analysis/controller.go`: the batch watch over rules                                                     |   No    |
|  [24]   | Canary analysis against metric checks with automatic rollback                      | `pkg/canary/`, its metric threshold checks                                                                                       |   No    |
|  [25]   | Agent on each NixOS machine polls branches, builds, switches                       | `internal/fetcher`, `internal/deployer`, `internal/manager`, `internal/store`                                                    |   No    |
|  [26]   | Push activation reverted unless confirmed in time (magic rollback)                 | `src/bin/activate.rs`, `src/deploy.rs`                                                                                           |   No    |
|  [27]   | Parallel push deploys to many NixOS machines                                       | None beyond [26]                                                                                                                 |   No    |
|  [28]   | Core server and periphery agents, Compose stacks from Git, schedules, alerts       | `bin/core/src/stack`, `bin/core/src/schedule.rs`, `bin/core/src/alert`, `bin/core/src/periphery`                                 |   No    |
|  [29]   | Agent polling Git or taking a webhook, reconciling Compose projects                | `internal/git`, `internal/docker`, `internal/gc`, `internal/commitstatus`                                                        |   No    |
|  [30]   | Push deploys over SSH with a lock and accessories                                  | `lib/kamal/cli/app.rb`, `lib/kamal/commands/lock.rb`, `lib/kamal/cli/lock.rb`                                                    |   No    |
|  [31]   | Proxy that swaps targets after health checks, pauses, and rollouts                 | `internal/server/rollout_controller.go`, `health_check.go`, `pause_controller.go`, `load_balancer.go`                            |   No    |
|  [32]   | Dashboard platform with preview deployments per pull request                       | Preview lifecycle and teardown on close, paths unresolved                                                                        |   No    |
|  [33]   | Dashboard platform with preview deployments                                        | None beyond [32]                                                                                                                 |   No    |
|  [34]   | Machines share state through Corrosion, a CRDT store, no control plane             | `internal/corrosion`, `internal/machine`                                                                                         |   No    |
|  [35]   | Polls registries and restarts containers                                           | None                                                                                                                             |   No    |
|  [36]   | Tenant control plane inside a host cluster                                         | Preview copies under `scheduling: 'cluster'`                                                                                     |   No    |
|  [37]   | Development namespaces with file sync                                              | None                                                                                                                             |   No    |
|  [38]   | Preview environments on Kubernetes                                                 | None                                                                                                                             |   No    |
|  [39]   | Plan and apply from pull request comments, per-directory locks, drift              | `server/core/locking`, `server/core/drift`, `server/core/planstore`, `server/events/`                                            |   No    |
|  [40]   | Jobs run in the CI a team already has, drift with issue notifications              | Its drift job and lock store, paths unresolved                                                                                   |   No    |
|  [41]   | Pull request automation with a drift view                                          | `code/src/hermes/lib/drift/state.ts`                                                                                             |   No    |
|  [42]   | Stacks with change detection and orchestration; drift through its cloud            | `commands/cloud/drift`, `cloudsync/create_drift.go`                                                                              |   No    |
|  [43]   | Runs, workspaces, and schedules                                                    | None                                                                                                                             |   No    |
|  [44]   | Kubernetes operator running plans on a schedule                                    | Scheduled plan per layer, paths unresolved                                                                                       |   No    |
|  [45]   | Flux reconciles Terraform objects                                                  | None                                                                                                                             |   No    |
|  [46]   | Compared state with live cloud APIs                                                | None                                                                                                                             |   No    |
|  [47]   | Plans, state, providers                                                            | Driven by `vendor` already (`ARCHITECTURE.md` section 02.4)                                                                      |   Yes   |
|  [48]   | Resource prices from Terraform plans through a pricing API                         | `internal/providers/terraform/`, `internal/resources`, `internal/prices`                                                         |   No    |
|  [49]   | Kubernetes allocation from Prometheus usage and a price configuration              | `core/pkg/cloud`, `core/pkg/compute`                                                                                             |   No    |
|  [50]   | Offline Terraform pricing with a self-hosted pricing API                           | `internal/pricing`, `internal/calculator`, `internal/catalog`                                                                    |   No    |
|  [51]   | Prices from plans by a pricing file                                                | None: archived                                                                                                                   |   No    |
|  [52]   | Terraform pricing library                                                          | None                                                                                                                             |   No    |
|  [53]   | Cloud inventory and cost                                                           | None                                                                                                                             |   No    |
|  [54]   | Release pull requests from conventional commits                                    | Release pull request flow for phase [08] slice D14                                                                               |   No    |
|  [55]   | Release pull requests and publishing for Rust crates                               | Crate publish order of a workspace                                                                                               |   No    |
|  [56]   | Builds and publishes binaries and installers per platform                          | Platform builds of the engine for slice D14                                                                                      |   No    |
|  [57]   | Builds and publishes Go releases                                                   | None beyond [56]                                                                                                                 |   No    |
|  [58]   | Versions and publishes from commits                                                | None beyond [54]                                                                                                                 |   No    |
|  [59]   | Versions and changelogs per package of a monorepo                                  | Version per published package                                                                                                    |   No    |

### [06.3]-[CATEGORY]

Strongest peers: Argo CD for reconciliation, sync order, and health; Kargo for promotion of one set of artifacts from stage to stage; Argo Rollouts for a release gated by metric analysis; Atlantis for plans in pull requests with locks; actionlint and zizmor for checks of a generated workflow; gh-workflow for typed workflow values in Rust.

Route: GitHub's runner, Forgejo's runner, and OpenTofu run as themselves; the generated workflow, releases, rollback, previews, drift, and cost are Zirbana's own, as `delivery.md` holds.

Best ideas to take:
- Health assessment per object and sync waves with hooks (Argo CD `controller/health.go`, `controller/hook.go`), the order of a release's steps
- Promotion of a fixed artifact set through stages with verification at each (Kargo freight), which `delivery.md` section 05.2 does with one artifacts record
- Analysis runs over metric queries deciding promote or abort (Argo Rollouts `analysis/`, Flagger `pkg/canary/`), Zirbana's batch watch over vmalert's alerts
- Activation reverted unless confirmed within a timeout (deploy-rs magic rollback), a guard for a machine baseline change that cuts the engine's own SSH access
- Typed workflow models and an expression parser in Rust (zizmor's `github-actions-models` and `github-actions-expressions`, gh-workflow), so `generate` checks expressions before GitHub does
- Expression typing and job graph checks (actionlint `expr_sema.go`, `rule_job_needs.go`), a check the gate can hold over each generated file
- Per-directory locks and a plan store tied to the pull request (Atlantis `server/core/locking`, `planstore`), close to the store's unit locks
- Drift reported as an issue from a job in the existing CI (OpenTaco), as decision [new-12] of `delivery.md` does
- Pull request generator for preview copies (Argo CD `applicationset/generators/pull_request.go`), the shape of `each: 'pull-request'`
- Offline pricing data shipped beside the tool (c3x), the form `delivery.md` section 05.8 takes for vendors with no price API

What every peer lacks:
- Every GitOps controller needs Kubernetes or NixOS and an agent on the target, where Zirbana pushes from CI with no agent (`DESIGN.md` section 24.1)
- Every workflow builder makes a person write the workflow in code; none derives the file from environments and runners
- No progressive delivery tool works on plain machines; each reads Kubernetes objects and a service mesh or ingress
- No drift tool covers containers, daemons, machine files, and vendor resources together; each covers Terraform state alone
- No cost tool prices a small machine vendor or B2, and OpenCost holds no Hetzner prices
- No preview tool gives each copy its own database instance and bucket on plain machines

Paths a deep-mining pass reads:
- `argoproj/argo-cd`: `controller/sync.go`, `controller/health.go`, `controller/hook.go`, `applicationset/generators/pull_request.go`, `gitops-engine`
- `akuity/kargo`: `pkg/controller/freight`
- `argoproj/argo-rollouts`: `analysis/`
- `serokell/deploy-rs`: `src/bin/activate.rs`
- `zizmorcore/zizmor`: `crates/github-actions-models`, `crates/github-actions-expressions`
- `rhysd/actionlint`: `expr_sema.go`, `expr_type.go`, `rule_*.go`
- `tailcallhq/gh-workflow`: `crates/gh-workflow/src/`
- `runatlantis/atlantis`: `server/core/locking`, `server/core/drift`, `server/core/planstore`
- `basecamp/kamal-proxy`: `internal/server/rollout_controller.go`, `internal/server/health_check.go`
- `moghtech/komodo`: `bin/core/src/stack`, `bin/core/src/schedule.rs`
- `c3xdev/c3x`: `internal/pricing`, `internal/catalog`

What no peer covers, Zirbana's to build: one workflow file derived from environments and runners, a release as an immutable manifest applied by a resumable operation on plain machines and a cluster alike, rollback with a pin, previews with their own instances, drift across every driver, and committed and modeled cost for every vendor.

Built code and phases it reshapes:
- `crates/store/src/bucket.rs` holds the unit locks and their release that Atlantis's and Kamal's locks parallel; no change follows
- Phase [08] slices D1 and D2 take a typed workflow model and an expression check from zizmor's crates and actionlint's rules in place of serializing plain `serde` records alone, a choice for the owner
- Slice D6 tasks and watch take Argo Rollouts' analysis model as its reference
- Slice D11 cost takes c3x's offline pricing form for vendors with no price API
- Slice D14 own publish takes cargo-dist and release-plz as references for platform builds and crate order

## [07]-[BRIEF_TABLE]

`BRIEF.md` section 06 lists 25 peers, and its observation and delivery rows hold Dagger (row [11]), comin (row [07]), Kamal, Coolify, Dokploy, Uncloud (row [09]), and Kamal, SST, Fly.io (row [24]). What it misses or misstates for this area:

| [INDEX] | [GAP]                                                                                                                        | [PEERS]                                                            |
| :-----: | :--------------------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------- |
|  [01]   | No telemetry pipeline, though Observation is an area of section 07                                                           | OpenTelemetry Collector, OBI, Vector, Fluent Bit, Alloy, Rotel     |
|  [02]   | No telemetry store or viewer                                                                                                 | VictoriaMetrics, VictoriaLogs, VictoriaTraces, Grafana, GreptimeDB |
|  [03]   | No rule, alert, or SLO peer                                                                                                  | Alertmanager, vmalert, Sloth, Pyrra, pint, GoAlert                 |
|  [04]   | No uptime or error tracking peer                                                                                             | Gatus, Upptime, Healthchecks, Sentry, Rustrak, Bugsink, GlitchTip  |
|  [05]   | No GitOps, progressive delivery, or promotion peer                                                                           | Argo CD, Flux, Kargo, Argo Rollouts, Flagger, deploy-rs            |
|  [06]   | No drift, plan-in-pull-request, or cost peer                                                                                 | Atlantis, OpenTaco, Terramate, Infracost, OpenCost, c3x            |
|  [07]   | No workflow builder or checker                                                                                               | gh-workflow, zizmor, actionlint, github-workflows-kt               |
|  [08]   | Row [09] says Compose-on-machines peers have no drift; Komodo and doco-cd reconcile Compose from Git on a poll               | Komodo, doco-cd                                                    |
|  [09]   | Row [09] omits that Coolify and Dokploy make preview deployments per pull request                                            | Coolify, Dokploy                                                   |
|  [10]   | Row [03] omits Aspire's standalone telemetry dashboard, and Aspire's repository is now `microsoft/aspire`                    | Aspire                                                             |
|  [11]   | Row [07] names comin alone of pull agents; deploy-rs and Colmena push to NixOS and deploy-rs reverts unconfirmed activations | deploy-rs, Colmena                                                 |

Releases that moved since `observation.md` and `delivery.md` read them on 2026-11-24 and 2026-11-25: VictoriaLogs v1.54.0 to v1.55.0, its Grafana plugin v0.34.0 to v0.35.0, OpenTelemetry Operator v0.163.0 to v0.164.0, Bugsink 2.6.3 to 2.7.1, `grafana/otel-lgtm` v0.41.1 to v0.41.2, Loki v3.7.10 to v3.7.11, otel-desktop-viewer v0.8.0 to v0.8.3, Infracost v0.10.50 to v0.10.51, and OpenCost v1.121.4 to v1.121.5.

## [08]-[SOURCES]

Pages and hosts outside the GitHub repositories each inventory row names, each read on 2026-11-29:

| [INDEX] | [FACT]                                                   | [URL]                                                                                                                                                                          | [DATE]                 |
| :-----: | :------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :--------------------- |
|  [01]   | Grafana Agent end of life 2025-11-01, Promtail LTS ended | `https://www.oreonit.com/promtail-grafana-agent-end-of-life-migrate-to-alloy/`                                                                                                 | 2026-11-25             |
|  [02]   | Promtail end of life per Alloy's documentation           | `https://span.observer/en/grafana-alloy-collector-replaces/`                                                                                                                   | 2026-11-10             |
|  [03]   | Quickwit under Datadog, Apache-2.0, v0.9.0 July 2026     | `https://basekick.net/blog/best-database-for-observability-2026`                                                                                                               | 2026-10-19             |
|  [04]   | Quickwit acquired January 2025, repository public        | `https://alexandre-vazquez.com/opensearch-loki-quickwit-clickhouse-observability-2026/`                                                                                        | 2026-07-22             |
|  [05]   | Highlight services deprecated 2026-02-28                 | `https://www.linkedin.com/posts/highlightio_hello-highlight-community-were-shifting-activity-7394843729746112513-h4Tc`                                                         | 2025-11-13             |
|  [06]   | OBI v1.0.0, Beyla donated in 2025                        | `https://opentelemetry.io/blog/2026/obi-v1-release/`                                                                                                                           | 2026-10-30             |
|  [07]   | Rotel: Rust Collector, few built-in processors           | `https://rotel.dev/blog/rotel-fast-and-efficient-opentelemetry-collection-in-rust/`; `https://blog.ncse.tw/rotel-rust-opentelemetry-collector-otelcol-clickhouse-alternative/` | 2025-08-05, 2026-08-26 |
|  [08]   | Rustrak: Sentry SDKs into PostgreSQL, in Rust            | `https://rustrak.dev/blog/introducing-rustrak/`                                                                                                                                | 2026-01-22             |
|  [09]   | Stackpit and TrapFall: Sentry-compatible Rust servers    | `https://gofranz.com/blog/stackpit-a-tiny-self-hosted-sentry/`; `https://blog.codecora.dev/self-host-rust-error-tracking-trapfall/`                                            | 2026-07-04, 2026-10-24 |
|  [10]   | OpenTaco formerly Digger, `ee/` under a paid license     | `https://revisit.tech/blog/terraform-and-opentofu-pull-requests-in-2026-revisit-atlantis-opentaco-and-stategraph-before-you-run-another-apply-from-a-laptop/`                  | 2026-11-08             |
|  [11]   | OpenCost request for Hetzner prices, open                | `https://github.com/opencost/opencost/issues/3523`                                                                                                                             | 2025-12-30             |
|  [12]   | Loopt reported, no repository found                      | `https://deniz.in/loopt-compiles-github-actions-workflows-written-in-typescript-python-go-or-rust`                                                                             | 2026-11-09             |
|  [13]   | Sloth and Pyrra rule counts and windows compared         | `https://computingforgeeks.com/slo-sloth-pyrra-prometheus-burn-rate-alerts/`                                                                                                   | 2026-11-14             |
|  [14]   | Upptime: Actions schedules, results in Git, issues       | `https://github.com/upptime/upptime` README                                                                                                                                    | 2026-11-29             |
|  [15]   | Go auto-instrumentation merging into OBI                 | `https://github.com/open-telemetry/opentelemetry-go-instrumentation` README                                                                                                    | 2026-11-29             |
|  [16]   | OpenTelemetry injector loaded by `LD_PRELOAD`            | `https://github.com/open-telemetry/opentelemetry-injector` README                                                                                                              | 2026-11-29             |
|  [17]   | Foundation SDK languages, generated by cog               | `https://github.com/grafana/grafana-foundation-sdk` README                                                                                                                     | 2026-11-29             |
|  [18]   | Forgejo v13.2.2                                          | `https://codeberg.org/api/v1/repos/forgejo/forgejo/releases`                                                                                                                   | 2026-11-19             |
|  [19]   | Forgejo runner v17.0.2                                   | `https://code.forgejo.org/api/v1/repos/forgejo/runner/releases`                                                                                                                | 2026-11-18             |
|  [20]   | GlitchTip v7.0.0, MIT                                    | `https://gitlab.com/api/v4/projects/glitchtip%2Fglitchtip-backend/releases`                                                                                                    | 2026-11-09             |
|  [21]   | Odigos repository answers 404                            | `https://api.github.com/repos/odigos-io/odigos`                                                                                                                                | 2026-11-29             |
