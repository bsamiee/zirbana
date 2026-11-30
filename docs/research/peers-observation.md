# [PEERS_OBSERVATION]

Peer inventory of observation and delivery: every project covering a telemetry pipeline, telemetry stores and reading, dashboards and alerts as code, uptime and probes, error tracking, and CI and delivery from a merge, as of 2026-11-29. Under the owner's ruling of 2026-11-29 Zirbana mines each peer for how it does its job (data model, configuration and rule model, key decisions, failure modes) and rebuilds a better form of its own in Rust, running a peer as itself only where it is a runtime or service whose rebuild would be absurd. Each inventory row names its GitHub repository as `owner/repo`, and its license, newest release, release date, and last push were read through `gh` and the GitHub API on 2026-11-29 from `https://github.com/<owner>/<repo>`; projects hosted elsewhere and facts outside a repository take a row of section 08. Worth-mining paths were read from each repository's tree at its default branch that day, and a mining pass confirms each mechanism in source. Each mechanism line states the project's design as its README and tree show it, and a line no source holds is marked unresolved. This file decides nothing.

Columns of every inventory:
- `[ACTIVITY]` is one of:
  - Maintained: a push within 30 days and a release within 12 months
  - Maintenance: pushes, no release in 12 months
  - Archived: the repository says so
  - Dead: the vendor ended the project
- `[AS_IS]` is one of:
  - Yes where the peer is a runtime or service Zirbana runs as itself (the Collector, a telemetry store, a CI host's runner)
  - Part where Zirbana runs only a piece of it
  - No where Zirbana mines it and builds its own
- `[WORTH_MINING]` names the design to study and its paths in the repository of the same row

## [01]-[TELEMETRY_PIPELINE]

### [01.1]-[INVENTORY]

| [INDEX] | [REPOSITORY]                                          | [FORM]                           | [LICENSE]  | [DATE]     | [ACTIVITY]  |
| :-----: | :---------------------------------------------------- | :------------------------------- | :--------- | :--------- | :---------- |
|  [01]   | `open-telemetry/opentelemetry-collector`              | Go library and `ocb` builder     | Apache-2.0 | 2026-11-23 | Maintained  |
|  [02]   | `open-telemetry/opentelemetry-collector-contrib`      | Go components                    | Apache-2.0 | 2026-11-24 | Maintained  |
|  [03]   | `open-telemetry/opentelemetry-collector-releases`     | Six distribution images          | Apache-2.0 | 2026-11-24 | Maintained  |
|  [04]   | `grafana/alloy`                                       | Go binary, image                 | Apache-2.0 | 2026-11-13 | Maintained  |
|  [05]   | `vectordotdev/vector`                                 | Rust binary, image               | MPL-2.0    | 2026-11-16 | Maintained  |
|  [06]   | `fluent/fluent-bit`                                   | C binary, image                  | Apache-2.0 | 2026-11-25 | Maintained  |
|  [07]   | `fluent/fluentd`                                      | Ruby daemon                      | Apache-2.0 | 2026-10-26 | Maintained  |
|  [08]   | `rotel-dev/rotel`                                     | Rust binary                      | Apache-2.0 | 2026-10-30 | Maintained  |
|  [09]   | `open-telemetry/otel-arrow`                           | Rust dataflow engine, Go         | Apache-2.0 | 2026-11-23 | Maintained  |
|  [10]   | `influxdata/telegraf`                                 | Go agent                         | MIT        | 2026-11-23 | Maintained  |
|  [11]   | `redpanda-data/connect`                               | Go stream processor              | Unstated   | 2026-11-27 | Maintained  |
|  [12]   | `tenzir/tenzir`                                       | C++ pipeline engine              | Apache-2.0 | 2026-11-26 | Maintained  |
|  [13]   | `honeycombio/refinery`                                | Go sampling proxy                | Apache-2.0 | 2026-11-23 | Maintained  |
|  [14]   | `aws-observability/aws-otel-collector`                | Collector distribution           | Unstated   | 2026-10-29 | Maintained  |
|  [15]   | `signalfx/splunk-otel-collector`                      | Collector distribution           | Apache-2.0 | 2026-11-19 | Maintained  |
|  [16]   | `SumoLogic/sumologic-otel-collector`                  | Collector distribution           | Apache-2.0 | 2026-11-11 | Maintained  |
|  [17]   | `observIQ/bindplane-otel-collector`                   | Collector distribution           | Apache-2.0 | 2026-11-23 | Maintained  |
|  [18]   | `SigNoz/signoz-otel-collector`                        | Collector distribution           | AGPL-3.0   | 2026-11-26 | Maintained  |
|  [19]   | `elastic/elastic-agent` (EDOT inside)                 | Agent with a Collector           | ELv2       | 2026-11-23 | Maintained  |
|  [20]   | `open-telemetry/opentelemetry-ebpf-instrumentation`   | Binary over eBPF, image          | Apache-2.0 | 2026-10-30 | Maintained  |
|  [21]   | `grafana/beyla`                                       | Grafana's build of [20]          | Apache-2.0 | 2026-11-25 | Maintained  |
|  [22]   | `open-telemetry/opentelemetry-go-instrumentation`     | Agent over eBPF for Go           | Apache-2.0 | 2026-11-20 | Archived    |
|  [23]   | `open-telemetry/opentelemetry-ebpf-profiler`          | Profiler over eBPF               | Apache-2.0 | None       | Maintained  |
|  [24]   | `coroot/coroot-node-agent`                            | Exporter over eBPF               | Apache-2.0 | 2026-11-17 | Maintained  |
|  [25]   | `pixie-io/pixie`                                      | Platform over eBPF on Kubernetes | Apache-2.0 | 2025-01-24 | Maintenance |
|  [26]   | `odigos-io/odigos`                                    | Instrumentation over eBPF        | Unresolved | Unresolved | Unresolved  |
|  [27]   | `open-telemetry/opentelemetry-operator`               | Kubernetes operator              | Apache-2.0 | 2026-11-25 | Maintained  |
|  [28]   | `open-telemetry/opentelemetry-injector`               | Zig shared library               | Apache-2.0 | 2026-11-19 | Maintained  |
|  [29]   | `open-telemetry/opentelemetry-js-contrib`             | Node instrumentations            | Apache-2.0 | 2026-11-12 | Maintained  |
|  [30]   | `open-telemetry/opentelemetry-python-contrib`         | Python distro                    | Apache-2.0 | 2026-11-19 | Maintained  |
|  [31]   | `open-telemetry/opentelemetry-dotnet-instrumentation` | .NET profiler agent              | Apache-2.0 | 2026-11-20 | Maintained  |
|  [32]   | `open-telemetry/opentelemetry-java-instrumentation`   | Java agent                       | Apache-2.0 | 2026-11-18 | Maintained  |
|  [33]   | `open-telemetry/opentelemetry-rust`                   | Rust crates                      | Apache-2.0 | 2026-10-09 | Maintained  |

[RELEASE]:
- `open-telemetry/opentelemetry-collector`: `v0.166.0`
- `open-telemetry/opentelemetry-collector-contrib`: `v0.166.0`
- `open-telemetry/opentelemetry-collector-releases`: `v0.166.0`
- `grafana/alloy`: `v1.22.0`
- `vectordotdev/vector`: `v0.62.0`
- `fluent/fluent-bit`: `v5.2.1`
- `fluent/fluentd`: `v1.20.1`
- `rotel-dev/rotel`: `v0.2.7`
- `open-telemetry/otel-arrow`: `rust/otap-dataflow/v0.67.0`
- `influxdata/telegraf`: `v1.40.4`
- `redpanda-data/connect`: `v4.120.0`
- `tenzir/tenzir`: `v6.23.3`
- `honeycombio/refinery`: `v3.5.1`
- `aws-observability/aws-otel-collector`: `v0.51.0`
- `signalfx/splunk-otel-collector`: `v0.165.1`
- `SumoLogic/sumologic-otel-collector`: `v0.165.0-sumo-0`
- `observIQ/bindplane-otel-collector`: `v1.113.1`
- `SigNoz/signoz-otel-collector`: `v0.144.19`
- `elastic/elastic-agent` (EDOT inside): `v9.5.7`
- `open-telemetry/opentelemetry-ebpf-instrumentation`: `v1.0.0`
- `grafana/beyla`: `v3.44.0`
- `open-telemetry/opentelemetry-go-instrumentation`: `v0.25.0`
- `open-telemetry/opentelemetry-ebpf-profiler`: None
- `coroot/coroot-node-agent`: `v1.38.3`
- `pixie-io/pixie`: `release/cloud/v0.1.9`
- `odigos-io/odigos`: Unresolved
- `open-telemetry/opentelemetry-operator`: `v0.164.0`
- `open-telemetry/opentelemetry-injector`: `v0.12.1`
- `open-telemetry/opentelemetry-js-contrib`: Per package
- `open-telemetry/opentelemetry-python-contrib`: Per package
- `open-telemetry/opentelemetry-dotnet-instrumentation`: `v1.20.0`
- `open-telemetry/opentelemetry-java-instrumentation`: `v2.34.0`
- `open-telemetry/opentelemetry-rust`: `opentelemetry-0.33.1`

- Alloy replaced both (section 08 rows [01] and [02]):
  - Grafana Agent reached end of life on 2025-11-01
  - Promtail's long-term support ended in early 2026
- OBI is Beyla donated to OpenTelemetry in 2025, its v1.0.0 published on 2026-10-30
- Go auto-instrumentation now states that it merges into OBI and is no longer maintained
- Odigos's repository answered 404 through the GitHub API on 2026-11-29 and a search found no successor
- Rust holds no zero-code instrumentation: OBI is the one route to spans of a Rust app with no SDK, and its capture of `rustls` traffic is unproven

### [01.2]-[DESIGN]

- [01]:
  - Mechanism: Pipelines of receivers, processors, exporters, connectors in one built binary
  - Worth mining: Persistent queue and batching: `exporter/exporterhelper/internal/queue/persistent_queue.go`, `.../queuebatch/`
  - As is: Yes
- [02]:
  - Mechanism: One component per protocol, OTTL for transforms, `file_storage` for offsets
  - Worth mining: `pkg/stanza/fileconsumer/internal/fingerprint`, `.../checkpoint`, `pkg/ottl`, `connector/countconnector`
  - As is: Yes
- [03]:
  - Mechanism: `ocb` manifests per distribution
  - Worth mining: `distributions/otelcol-otlp/manifest.yaml`, `distributions/otelcol-k8s/manifest.yaml`
  - As is: Part
- [04]:
  - Mechanism: Collector components as a live graph under its own configuration language
  - Worth mining: Component controller `internal/runtime`, Docker log source `internal/component/loki/source/docker`
  - As is: No
- [05]:
  - Mechanism: Sources, VRL transforms, sinks, with memory or disk buffers per sink
  - Worth mining: Disk buffer `lib/vector-buffers/src/variants/disk_v2`, reload `src/topology/running.rs`
  - As is: No
- [06]:
  - Mechanism: Input, filter, output plugins over chunks buffered in memory and on disk
  - Worth mining: Chunk store `lib/chunkio`, `src/flb_input_chunk.c`, `src/flb_storage.c`
  - As is: No
- [07]:
  - Mechanism: Tag routing through buffered output plugins
  - Worth mining: Superseded by [06] for the same design
  - As is: No
- [08]:
  - Mechanism: OTLP receive and export in Rust over bounded channels, processors in Python or Rust
  - Worth mining: `src/bounded_channel.rs`, `src/topology`, `src/receivers`, `rotel_rust_processor_sdk`
  - As is: No
- [09]:
  - Mechanism: OpenTelemetry's own Rust pipeline over Arrow batches, a controller and channels
  - Worth mining: `rust/otap-dataflow/crates/` (`channel`, `controller`, `config`, `control-channel`)
  - As is: No
- [10]:
  - Mechanism: Plugin agent with input, processor, aggregator, output stages
  - Worth mining: None beyond [02]
  - As is: No
- [11]:
  - Mechanism: Declarative stream processor with Bloblang mappings
  - Worth mining: None for telemetry
  - As is: No
- [12]:
  - Mechanism: Security pipelines in its own query language
  - Worth mining: None for this area
  - As is: No
- [13]:
  - Mechanism: Tail sampling that holds whole traces before deciding
  - Worth mining: `collect`, `sample`, and `route` packages
  - As is: No
- [14]:
  - Mechanism: `ocb` build adding AWS exporters
  - Worth mining: None beyond [03]
  - As is: No
- [15]:
  - Mechanism: `ocb` build adding Splunk exporters
  - Worth mining: None beyond [03]
  - As is: No
- [16]:
  - Mechanism: `ocb` build adding Sumo Logic exporters
  - Worth mining: None beyond [03]
  - As is: No
- [17]:
  - Mechanism: `ocb` build managed remotely through OpAMP
  - Worth mining: Remote configuration through OpAMP, paths unresolved
  - As is: No
- [18]:
  - Mechanism: `ocb` build adding a ClickHouse exporter for SigNoz
  - Worth mining: None beyond [03]
  - As is: No
- [19]:
  - Mechanism: Elastic's Collector inside its agent
  - Worth mining: None beyond [03]
  - As is: No
- [20]:
  - Mechanism: eBPF probes on network syscalls and per-runtime uprobes emitting spans and RED metrics
  - Worth mining: `bpf/generictracer`, `bpf/gotracer`, `bpf/logenricher`
  - As is: Yes
- [21]:
  - Mechanism: [20] with Grafana's defaults
  - Worth mining: None beyond [20]
  - As is: No
- [22]:
  - Mechanism: Go uprobes per library version
  - Worth mining: Superseded by [20]
  - As is: No
- [23]:
  - Mechanism: Whole-host stack sampling across runtimes
  - Worth mining: Profiles leave the form: OTLP profiles are Development
  - As is: No
- [24]:
  - Mechanism: eBPF container metrics as a Prometheus exporter
  - Worth mining: Container and TCP metrics with no app change, paths unresolved
  - As is: No
- [25]:
  - Mechanism: Kubernetes-native eBPF capture into in-cluster tables
  - Worth mining: None
  - As is: No
- [26]:
  - Mechanism: Unresolved
  - Worth mining: Unresolved
  - As is: No
- [27]:
  - Mechanism: Webhook injecting per-language init containers and variables into pods
  - Worth mining: `autoinstrumentation/{nodejs,python,dotnet}`, `internal/instrumentation/{dotnet,helper,exporter}.go`
  - As is: Part
- [28]:
  - Mechanism: `LD_PRELOAD` library setting instrumentation variables per runtime at process start
  - Worth mining: `src/config.zig`, `src/dotnet.zig`, the per-runtime detection beside them
  - As is: No
- [29]:
  - Mechanism: `auto-instrumentations-node` loaded by `--import`
  - Worth mining: Its `register` entry and `import-in-the-middle` hook order
  - As is: Part
- [30]:
  - Mechanism: `opentelemetry-distro` with `sitecustomize`
  - Worth mining: Distro's configurator and `opentelemetry-instrument`
  - As is: Part
- [31]:
  - Mechanism: CLR profiler and startup hooks
  - Worth mining: Its environment variable contract
  - As is: Part
- [32]:
  - Mechanism: Java agent attached at JVM start
  - Worth mining: None: Java is no base of the product
  - As is: No
- [33]:
  - Mechanism: SDK, OTLP exporter, and `opentelemetry-proto` messages
  - Worth mining: `opentelemetry-proto` messages, linked already for act records
  - As is: Part

### [01.3]-[CATEGORY]

Strongest peer: the OpenTelemetry Collector, built per machine by `ocb` from its contrib components, which `docs/design/observation.md` already chose and measured; OBI is the strongest zero-code capture and the one that reaches a Rust app.

Route: the Collector and OBI run as themselves; the configuration renderer, the manifest, and every join of `docs/design/observation.md` section 03 are Zirbana's own Rust.

Best ideas to take:
- Persistent sending queue and file offsets that survive a kill (Collector, `exporterhelper` and `fileconsumer`), held in `docs/design/observation.md`
- File fingerprints over the first bytes of a file in place of inode and path, so a rotated file is never read twice (Collector `fingerprint`, Fluent Bit `chunkio`)
- Disk buffer per sink with acknowledged deletes (Vector `disk_v2`)
- Bounded channels end to end, so pressure reaches the producer in place of memory (Rotel, OTAP dataflow)
- Process-start injection of instrumentation variables with no image change (OpenTelemetry injector), a form for daemons and `exec` processes on a machine
- Whole-trace tail sampling that waits for a trace's last span (Refinery), the field the device fleet of `BRIEF.md` would ask for

What every peer lacks:
- No pipeline bounds one producer's share of a shared process: each refuses all producers at its memory limit, as `docs/design/observation.md` showed for the Collector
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

What no peer covers, Zirbana's to build: every join of `docs/design/observation.md` section 03 written from one statement, the per-machine sizing from measured producer bounds, and the export of act records and `exec` output before a Collector exists.

Built code and phases it reshapes:
- `crates/planner/src/variables.rs` sets the `OTEL_*` variables and `crates/planner/src/docker.rs` the `json-file` log driver; both stand, since both follow the Collector's own contract
- Phase [O] slice O1 Collector stays a built distribution
- Injector of row [28] is a candidate, to be tried, for the `exec` layers of slice O2 zero-code in place of a layer folder per platform
- Rotel and OTAP dataflow are the Rust pipelines a later rebuild of the Collector would start from (section 08 row [06]):
  - Neither holds `file_log`, `sql_query`, or `http_check` today

## [02]-[STORES_AND_READING]

### [02.1]-[INVENTORY]

| [INDEX] | [REPOSITORY]                              | [LICENSE]  | [RELEASE]             | [DATE]     | [ACTIVITY] |
| :-----: | :---------------------------------------- | :--------- | :-------------------- | :--------- | :--------- |
|  [01]   | `VictoriaMetrics/VictoriaMetrics`         | Apache-2.0 | `v1.157.0`            | 2026-11-23 | Maintained |
|  [02]   | `VictoriaMetrics/VictoriaLogs`            | Apache-2.0 | `v1.55.0`             | 2026-11-27 | Maintained |
|  [03]   | `VictoriaMetrics/VictoriaTraces`          | Apache-2.0 | `v0.13.0`             | 2026-11-05 | Maintained |
|  [04]   | `VictoriaMetrics/victorialogs-datasource` | Apache-2.0 | `v0.35.0`             | 2026-11-27 | Maintained |
|  [05]   | `prometheus/prometheus`                   | Apache-2.0 | `v3.16.0`             | 2026-11-05 | Maintained |
|  [06]   | `thanos-io/thanos`                        | Apache-2.0 | `v0.42.5`             | 2026-10-27 | Maintained |
|  [07]   | `cortexproject/cortex`                    | Apache-2.0 | `v1.22.0`             | 2026-11-20 | Maintained |
|  [08]   | `grafana/mimir`                           | AGPL-3.0   | `mimir-3.2.6`         | 2026-11-18 | Maintained |
|  [09]   | `grafana/loki`                            | AGPL-3.0   | `v3.7.11`             | 2026-11-27 | Maintained |
|  [10]   | `grafana/tempo`                           | AGPL-3.0   | `v3.1.1`              | 2026-10-21 | Maintained |
|  [11]   | `grafana/pyroscope`                       | AGPL-3.0   | `v2.4.4`              | 2026-11-20 | Maintained |
|  [12]   | `grafana/grafana`                         | AGPL-3.0   | `v13.3.2`             | 2026-11-24 | Maintained |
|  [13]   | `grafana/docker-otel-lgtm`                | Apache-2.0 | `v0.41.2`             | 2026-11-27 | Maintained |
|  [14]   | `SigNoz/signoz`                           | Open core  | `v0.152.0`            | 2026-11-26 | Maintained |
|  [15]   | `openobserve/openobserve`                 | AGPL-3.0   | `v1.2.0`              | 2026-11-24 | Maintained |
|  [16]   | `ClickHouse/ClickStack` (HyperDX)         | MIT        | `@hyperdx/app@2.47.0` | 2026-11-23 | Maintained |
|  [17]   | `ClickHouse/ClickHouse`                   | Apache-2.0 | `v26.9.42.15-stable`  | 2026-11-29 | Maintained |
|  [18]   | `uptrace/uptrace`                         | AGPL-3.0   | `v2.1.0`              | 2026-11-14 | Maintained |
|  [19]   | `quickwit-oss/quickwit`                   | Apache-2.0 | `v0.9.3`              | 2026-10-22 | Maintained |
|  [20]   | `GreptimeTeam/greptimedb`                 | Apache-2.0 | `v1.3.1`              | 2026-11-13 | Maintained |
|  [21]   | `parseablehq/parseable`                   | AGPL-3.0   | `v3.2.8`              | 2026-11-28 | Maintained |
|  [22]   | `influxdata/influxdb`                     | Apache-2.0 | `v3.12.3`             | 2026-11-23 | Maintained |
|  [23]   | `metrico/gigapipe` (qryn)                 | AGPL-3.0   | `v5.6.3`              | 2026-11-24 | Maintained |
|  [24]   | `jaegertracing/jaeger`                    | Apache-2.0 | `v2.23.0`             | 2026-11-05 | Maintained |
|  [25]   | `openzipkin/zipkin`                       | Apache-2.0 | 3.6.1                 | 2026-04-08 | Maintained |
|  [26]   | `apache/skywalking`                       | Apache-2.0 | `v11.1.0`             | 2026-11-06 | Maintained |
|  [27]   | `coroot/coroot`                           | Apache-2.0 | `v1.29.4`             | 2026-11-18 | Maintained |
|  [28]   | `netdata/netdata`                         | GPL-3.0    | `v2.13.0`             | 2026-11-19 | Maintained |
|  [29]   | `parca-dev/parca`                         | Apache-2.0 | `v0.30.0`             | 2026-11-06 | Maintained |
|  [30]   | `OneUptime/oneuptime`                     | Open core  | 18.0.0                | 2026-11-29 | Maintained |
|  [31]   | `highlight/highlight`                     | Open core  | `docker-v0.5.6`       | 2025-08-08 | Dead       |
|  [32]   | `perses/perses`                           | Apache-2.0 | `v0.55.1`             | 2026-11-02 | Maintained |
|  [33]   | `microsoft/aspire` (dashboard)            | MIT        | `v17.0.0`             | 2026-11-18 | Maintained |
|  [34]   | `CtrlSpice/otel-desktop-viewer`           | Apache-2.0 | `v0.8.3`              | 2026-11-30 | Maintained |
|  [35]   | `ymtdzzz/otel-tui`                        | Apache-2.0 | `v0.7.6`              | 2026-11-21 | Maintained |

[FORM]:
- `VictoriaMetrics/VictoriaMetrics`: Go binary, image; vmalert inside
- `VictoriaMetrics/VictoriaLogs`: Go binary, image
- `VictoriaMetrics/VictoriaTraces`: Go binary, image
- `VictoriaMetrics/victorialogs-datasource`: Grafana plugin
- `prometheus/prometheus`: Go binary, image
- `thanos-io/thanos`: Go components over object storage
- `cortexproject/cortex`: Go microservices
- `grafana/mimir`: Go, monolithic or microservices
- `grafana/loki`: Go, monolithic or microservices
- `grafana/tempo`: Go, monolithic or microservices
- `grafana/pyroscope`: Go
- `grafana/grafana`: Go server, image
- `grafana/docker-otel-lgtm`: One image: Collector and LGTM
- `SigNoz/signoz`: Go and TypeScript over ClickHouse
- `openobserve/openobserve`: Rust over Parquet in object storage
- `ClickHouse/ClickStack` (HyperDX): TypeScript over ClickHouse
- `ClickHouse/ClickHouse`: C++ server
- `uptrace/uptrace`: Go over ClickHouse and PostgreSQL
- `quickwit-oss/quickwit`: Rust over object storage
- `GreptimeTeam/greptimedb`: Rust columnar database
- `parseablehq/parseable`: Rust over object storage
- `influxdata/influxdb`: Rust (InfluxDB 3)
- `metrico/gigapipe` (qryn): Go over ClickHouse
- `jaegertracing/jaeger`: Collector-based Go binary
- `openzipkin/zipkin`: Java server
- `apache/skywalking`: Java APM
- `coroot/coroot`: Go APM over ClickHouse and Prometheus
- `netdata/netdata`: Per-node agent
- `parca-dev/parca`: Profiles store
- `OneUptime/oneuptime`: TypeScript over ClickHouse
- `highlight/highlight`: Go and TypeScript over ClickHouse
- `perses/perses`: Go server, CUE schemas, Go SDK
- `microsoft/aspire` (dashboard): .NET server, standalone image
- `CtrlSpice/otel-desktop-viewer`: Local OTLP viewer
- `ymtdzzz/otel-tui`: Terminal OTLP viewer

- Quickwit (section 08 rows [03] and [04]):
  - Joined Datadog in January 2025 and relicensed to Apache-2.0
  - Published v0.9.0 in July 2026 as its first numbered release since mid-2024
- Highlight's hosted services ended on 2026-02-28 under LaunchDarkly, and no self-hosted release followed docker-v0.5.6 (section 08 row [05])
- HyperDX's repository answers at `ClickHouse/ClickStack`, and Aspire's at `microsoft/aspire`
- ClickHouse's newest published release on 2026-11-29 was a 26.9 backport; `docs/design/observation.md` read v26.11.1.2942-stable on 2026-11-24

### [02.2]-[DESIGN]

- [01]:
  - Mechanism: Merge-tree time series, PromQL superset, OTLP ingest, vmalert as evaluator
  - Worth mining: `app/vmalert/rule/alerting.go`, `app/vmalert/rule/group.go`, `app/vmalert/replay.go`
  - As is: Yes
- [02]:
  - Mechanism: Log streams by field set, LogsQL, live tail, byte-capped retention
  - Worth mining: Stream and retention flags, paths unresolved
  - As is: Yes
- [03]:
  - Mechanism: Spans as VictoriaLogs records, Jaeger and Tempo query APIs
  - Worth mining: Jaeger API served over a log store
  - As is: Yes
- [04]:
  - Mechanism: Grafana datasource for LogsQL
  - Worth mining: None
  - As is: Part
- [05]:
  - Mechanism: TSDB with head and blocks, rule manager, native OTLP ingest
  - Worth mining: Rule state, `for`, and `keep_firing_for`: `rules/manager.go`, `rules/alerting.go`, `rules/group.go`
  - As is: No
- [06]:
  - Mechanism: Sidecar and store gateway over blocks in object storage
  - Worth mining: Cluster form of metrics, phase [11]
  - As is: No
- [07]:
  - Mechanism: Horizontally sharded Prometheus
  - Worth mining: Superseded by [08] for the same design
  - As is: No
- [08]:
  - Mechanism: Sharded ingesters over object storage, OTLP with promotion lists
  - Worth mining: Grafana Cloud's store: `pkg/util/validation/limits.go` options a hosted form sets
  - As is: Part
- [09]:
  - Mechanism: Label index and compressed chunks in object storage, LogQL
  - Worth mining: Ruler `pkg/ruler/`, log patterns `pkg/pattern`
  - As is: Part
- [10]:
  - Mechanism: Traces as Parquet blocks in object storage, TraceQL
  - Worth mining: Hosted form's trace store
  - As is: Part
- [11]:
  - Mechanism: Profiles in object storage
  - Worth mining: None: profiles leave the form
  - As is: No
- [12]:
  - Mechanism: Panels over datasources, provisioning files, HTTP API, Git Sync
  - Worth mining: Provisioning formats and the dashboard HTTP API
  - As is: Yes
- [13]:
  - Mechanism: Every LGTM member in one image
  - Worth mining: None: measured at 1.2 GiB idle in `docs/design/observation.md`
  - As is: No
- [14]:
  - Mechanism: One query builder over ClickHouse tables for all signals, its own Alertmanager
  - Worth mining: `pkg/querybuilder`, `pkg/alertmanager`
  - As is: No
- [15]:
  - Mechanism: Rust ingest into Parquet on object storage, DataFusion queries
  - Worth mining: `src/compaction`, `src/db`
  - As is: No
- [16]:
  - Mechanism: Schema-on-ClickHouse for all signals, session replay, search syntax
  - Worth mining: Its ClickHouse table layout for OTLP
  - As is: No
- [17]:
  - Mechanism: Columnar analytical server
  - Worth mining: Analytical category, outside telemetry
  - As is: No
- [18]:
  - Mechanism: ClickHouse spans and metrics, PostgreSQL metadata
  - Worth mining: None beyond [16]
  - As is: No
- [19]:
  - Mechanism: Tantivy splits searched in object storage
  - Worth mining: Split format, a design for logs kept in a bucket
  - As is: No
- [20]:
  - Mechanism: One columnar engine over object storage for metrics, logs, traces; PromQL and SQL
  - Worth mining: `src/metric-engine`, `src/mito2`, `src/promql`, `src/log-query`, `src/pipeline`
  - As is: No
- [21]:
  - Mechanism: Logs into Parquet on object storage, SQL
  - Worth mining: Ingest into Parquet, paths unresolved
  - As is: No
- [22]:
  - Mechanism: Arrow, DataFusion, Parquet engine for metrics and events
  - Worth mining: Design of [20] in another vendor's hands
  - As is: No
- [23]:
  - Mechanism: Loki, Prometheus, and Tempo APIs over ClickHouse
  - Worth mining: None
  - As is: No
- [24]:
  - Mechanism: Collector distribution with storage extensions
  - Worth mining: Collector-based server, a design for a single trace store binary
  - As is: No
- [25]:
  - Mechanism: Trace server
  - Worth mining: None
  - As is: No
- [26]:
  - Mechanism: Agents and an OAP server
  - Worth mining: None
  - As is: No
- [27]:
  - Mechanism: eBPF APM that derives service maps and inspections
  - Worth mining: Built-in inspections per member, paths unresolved
  - As is: No
- [28]:
  - Mechanism: Per-node agent, per-second metrics, anomaly models
  - Worth mining: None
  - As is: No
- [29]:
  - Mechanism: Profiles
  - Worth mining: None
  - As is: No
- [30]:
  - Mechanism: Monitors, status page, incidents, on-call, logs, APM in one product
  - Worth mining: Covered in section 04
  - As is: No
- [31]:
  - Mechanism: Error, session, log, trace product
  - Worth mining: None
  - As is: No
- [32]:
  - Mechanism: Dashboards as code with CUE schemas and Go SDK, Prometheus, Tempo, Loki reads
  - Worth mining: Covered in section 03
  - As is: No
- [33]:
  - Mechanism: In-memory OTLP store with a resource model and a web viewer
  - Worth mining: `src/Aspire.Dashboard/Otlp/Model`, `OtlpTraceService.cs`, `OtlpLogsService.cs`
  - As is: No
- [34]:
  - Mechanism: In-memory OTLP trace viewer
  - Worth mining: None beyond [33]
  - As is: No
- [35]:
  - Mechanism: Terminal OTLP viewer
  - Worth mining: Terminal reading of traces, a model for `zirbana logs`
  - As is: No

### [02.3]-[CATEGORY]

Strongest peer: VictoriaMetrics, VictoriaLogs, and VictoriaTraces with vmalert, chosen and measured in `docs/design/observation.md`, idling together at a tenth of one ClickHouse's memory; GreptimeDB is the strongest Rust store holding metrics, logs, and traces in one engine.

Route: the Victoria stores, vmalert, Alertmanager, and Grafana run as themselves; the read plane of `docs/design/observation.md` is Zirbana's own, and Mimir, Loki, and Tempo are reached only as Grafana Cloud's hosted form.

Best ideas to take:
- Rule replay over history before a rule is trusted (vmalert `replay.go`), a check `plan` could run on each derived and stated rule
- `keep_firing_for` and rule state restore (Prometheus `rules/alerting.go`, vmalert over remote read)
- One query model over every signal (SigNoz `querybuilder`, GreptimeDB's PromQL and SQL over one engine), the shape of the observation interface
- Log patterns grouped by template (Loki `pkg/pattern`), a reading capability no form of `docs/design/observation.md` holds
- In-memory OTLP model keyed by resource (Aspire `Otlp/Model`), a form for `local` that `docs/design/observation.md` refused for its lack of PromQL and LogsQL

What every peer lacks:
- No store is told what a backend holds: every one waits for data and lets a person write its dashboards, where Zirbana derives both
- No store bounds one tenant of a shared store by disk the way a backend's apps need it, so `docs/design/observation.md` gives the instance a loop filesystem of its own
- All-in-one products (SigNoz, ClickStack, OpenObserve, OneUptime):
  - Take ClickHouse or one process for every signal
  - Idle at 1 to 1.4 GiB where measured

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

| [INDEX] | [REPOSITORY]                              | [LICENSE]    | [RELEASE]        | [DATE]     | [ACTIVITY]  |
| :-----: | :---------------------------------------- | :----------- | :--------------- | :--------- | :---------- |
|  [01]   | `grafana/grafana-foundation-sdk`          | Apache-2.0   | Branches, no tag | 2026-11-30 | Maintained  |
|  [02]   | `grafana/cog`                             | Apache-2.0   | `v0.2.4`         | 2026-10-29 | Maintained  |
|  [03]   | `grafana/grafonnet`                       | Apache-2.0   | None             | 2026-11-17 | Maintained  |
|  [04]   | `grafana-cold-storage/grizzly`            | Apache-2.0   | `v0.7.1`         | 2025-01-22 | Archived    |
|  [05]   | `grafana/grafana-operator`                | Apache-2.0   | `v5.26.0`        | 2026-11-16 | Maintained  |
|  [06]   | `grafana/terraform-provider-grafana`      | MPL-2.0      | `v4.55.0`        | 2026-11-13 | Maintained  |
|  [07]   | `perses/perses`                           | Apache-2.0   | `v0.55.1`        | 2026-11-02 | Maintained  |
|  [08]   | `perses/community-mixins`                 | Apache-2.0   | None             | 2026-11-27 | Maintained  |
|  [09]   | `prometheus/alertmanager`                 | Apache-2.0   | `v0.35.1`        | 2026-11-24 | Maintained  |
|  [10]   | `prometheus-operator/prometheus-operator` | Apache-2.0   | `v0.95.2`        | 2026-11-12 | Maintained  |
|  [11]   | `prometheus-operator/kube-prometheus`     | Apache-2.0   | `v0.19.0`        | 2026-09-24 | Maintained  |
|  [12]   | `monitoring-mixins/mixtool`               | Apache-2.0   | None             | 2026-11-23 | Maintained  |
|  [13]   | `cloudflare/pint`                         | Apache-2.0   | `v0.90.0`        | 2026-11-11 | Maintained  |
|  [14]   | `slok/sloth`                              | Apache-2.0   | `v0.16.0`        | 2026-04-04 | Maintained  |
|  [15]   | `prometheus-community/pyrra`              | Apache-2.0   | `v0.10.2`        | 2026-09-18 | Maintained  |
|  [16]   | `OpenSLO/OpenSLO`                         | Apache-2.0   | None             | 2026-11-17 | Maintained  |
|  [17]   | `OpenSLO/oslo`                            | Apache-2.0   | `v0.13.0`        | 2025-06-29 | Maintenance |
|  [18]   | `google/slo-generator`                    | Apache-2.0   | `v2.6.0`         | 2024-02-19 | Maintenance |
|  [19]   | `keephq/keep`                             | Open core    | `v0.55.0`        | 2026-11-03 | Maintained  |
|  [20]   | `target/goalert`                          | Apache-2.0   | `v0.35.0`        | 2026-09-21 | Maintained  |
|  [21]   | `grafana-cold-storage/oncall`             | AGPL-3.0     | `v1.16.11`       | 2026-02-11 | Archived    |
|  [22]   | `prymitive/karma`                         | Apache-2.0   | `v0.134`         | 2026-10-22 | Maintained  |
|  [23]   | `binwiederhier/ntfy`                      | Apache-2.0   | `v2.38.3`        | 2026-11-27 | Maintained  |
|  [24]   | `caronc/apprise`                          | BSD-2-Clause | `v2.3.0`         | 2026-11-20 | Maintained  |

[FORM]:
- `grafana/grafana-foundation-sdk`: Builders in Go, TypeScript, Python, PHP, Java
- `grafana/cog`: Go code generator
- `grafana/grafonnet`: Jsonnet library
- `grafana-cold-storage/grizzly`: Go CLI
- `grafana/grafana-operator`: Kubernetes operator
- `grafana/terraform-provider-grafana`: Terraform provider
- `perses/perses`: CUE schemas, Go SDK, CLI
- `perses/community-mixins`: Go dashboards and rules
- `prometheus/alertmanager`: Go binary, image
- `prometheus-operator/prometheus-operator`: Kubernetes operator, `PrometheusRule`
- `prometheus-operator/kube-prometheus`: Jsonnet mixins
- `monitoring-mixins/mixtool`: Go CLI for mixins
- `cloudflare/pint`: Go rule linter
- `slok/sloth`: Go SLO rule generator
- `prometheus-community/pyrra`: Go SLO operator and UI
- `OpenSLO/OpenSLO`: Specification
- `OpenSLO/oslo`: Go CLI
- `google/slo-generator`: Python
- `keephq/keep`: Python alert platform
- `target/goalert`: Go on-call service
- `grafana-cold-storage/oncall`: Python on-call service
- `prymitive/karma`: Alertmanager dashboard
- `binwiederhier/ntfy`: Go push server
- `caronc/apprise`: Python notification library

- Grafana moved Grizzly and OnCall OSS to its `grafana-cold-storage` organization, both archived, OnCall on 2026-03-24
- Pyrra moved under `prometheus-community`
- Grafana Foundation SDK publishes from `release-v2` and similar branches with no GitHub release
- SDK comes from cog, which generates it from Grafana's schemas and holds no Rust target in its README

### [03.2]-[DESIGN]

- [01]:
  - Mechanism: Builders per language generated from Grafana's dashboard and alerting schemas
  - Worth mining: `.cog/config.yaml`, `.cog/resources/alerting/builder-transforms/`
  - As is: No
- [02]:
  - Mechanism: Schema-to-builder generator with per-language transforms
  - Worth mining: Same shape as Zirbana's generated builders; its transform model
  - As is: No
- [03]:
  - Mechanism: Jsonnet dashboards generated from schemas
  - Worth mining: None beyond [01]
  - As is: No
- [04]:
  - Mechanism: Jsonnet dashboards pushed to Grafana's API
  - Worth mining: None
  - As is: No
- [05]:
  - Mechanism: CRDs reconciled into Grafana's API
  - Worth mining: Its API call order for folders, datasources, dashboards
  - As is: No
- [06]:
  - Mechanism: Terraform resources over Grafana's API
  - Worth mining: Dashboard and alerting resources: the calls a hosted form makes
  - As is: No
- [07]:
  - Mechanism: Dashboards as typed CUE and Go values, validated by schema
  - Worth mining: `go-sdk/dashboard`, `go-sdk/panel`, `cue/model`, `cue/dac-utils`
  - As is: No
- [08]:
  - Mechanism: Dashboards and rules per subject written once
  - Worth mining: Per-member dashboards and rules, the set a catalog member brings
  - As is: No
- [09]:
  - Mechanism: Routing tree, grouping, inhibition, silences, notification log
  - Worth mining: `dispatch/route.go`, `dispatch/dispatch.go`, `inhibit/inhibit.go`, `silence/`, `nflog/nflog.go`
  - As is: Yes
- [10]:
  - Mechanism: Rule CRDs selected into Prometheus
  - Worth mining: None
  - As is: No
- [11]:
  - Mechanism: Mixins of dashboards and rules per subject
  - Worth mining: Kubernetes rules, a source of derived rules for phase [11]
  - As is: No
- [12]:
  - Mechanism: Lints and renders mixins
  - Worth mining: None
  - As is: No
- [13]:
  - Mechanism: Rule checks against a live Prometheus: absent series, `for`, comparisons
  - Worth mining: `internal/checks/alerts_absent.go`, `alerts_for.go`, `alerts_comparison.go`
  - As is: No
- [14]:
  - Mechanism: SLO spec to recording rules and multi-window multi-burn-rate alerts
  - Worth mining: `pkg/prometheus/alertwindows/v1/v1.go`, `internal/alert`
  - As is: No
- [15]:
  - Mechanism: SLO object to recording and alerting rules, a budget UI
  - Worth mining: `slo/rules.go`, `slo/promql.go`
  - As is: No
- [16]:
  - Mechanism: Vendor-neutral SLO, SLI, and alert policy documents
  - Worth mining: Field names of an SLO value
  - As is: No
- [17]:
  - Mechanism: OpenSLO validation and conversion
  - Worth mining: None
  - As is: No
- [18]:
  - Mechanism: SLO computation from backends
  - Worth mining: None
  - As is: No
- [19]:
  - Mechanism: Alerts from many sources deduplicated, correlated, run through workflows
  - Worth mining: `keep/rulesengine`, `keep/workflowmanager`
  - As is: No
- [20]:
  - Mechanism: Schedules, rotations, escalation policies, acknowledgment
  - Worth mining: `escalation/`, `schedule/`, `notification/`
  - As is: No
- [21]:
  - Mechanism: On-call service
  - Worth mining: None
  - As is: No
- [22]:
  - Mechanism: Grouped read view of Alertmanager
  - Worth mining: None
  - As is: No
- [23]:
  - Mechanism: Push to phones over HTTP topics
  - Worth mining: Self-hosted page destination beside PagerDuty
  - As is: No
- [24]:
  - Mechanism: One URL scheme per notification service
  - Worth mining: None
  - As is: No

### [03.3]-[CATEGORY]

Strongest peer: Alertmanager for routing, grouping, inhibition, and silences, run as itself; Sloth for rules generated from a declared objective.

Route: Alertmanager and vmalert run as themselves; conditions, derived rules, rendering to PromQL, dashboards, and the relay's issues are Zirbana's own.

Best ideas to take:
- Multi-window multi-burn-rate alerts from one objective (Sloth `alertwindows`, Pyrra `slo/rules.go`), the form the developer platform's SLO-watched rollouts ask for and `docs/design/observation.md` lacks
- Live checks of each rule against the store before it is applied: a rule over a series that never existed is refused (pint `alerts_absent.go`)
- Builders per language generated from one schema with per-language transforms (cog):
  - Zirbana's builder generator already does so and can compare against cog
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

What no peer covers, Zirbana's to build: the condition set of `docs/design/observation.md`, its derived rules and dashboards, one rule file over every form, and alerts as issues through the relay.

Built code and phases it reshapes: none built; phase [O] slices O2 rules and O3 alerts stand, and an SLO condition beside `count`, `ratio`, `percentile`, `current`, and `absent` is a candidate the owner rules on.

## [04]-[UPTIME_AND_PROBES]

### [04.1]-[INVENTORY]

- [01]:
  - Repository: `TwiN/gatus`
  - Form: Go binary, image
  - License: Apache-2.0
  - Release: `v5.38.0`
  - Date: 2026-10-28
  - Activity: Maintained
- [02]:
  - Repository: `louislam/uptime-kuma`
  - Form: Node service, image
  - License: MIT
  - Release: 2.5.12
  - Date: 2026-11-17
  - Activity: Maintained
- [03]:
  - Repository: `prometheus/blackbox_exporter`
  - Form: Go exporter
  - License: Apache-2.0
  - Release: `v0.29.1`
  - Date: 2026-10-21
  - Activity: Maintained
- [04]:
  - Repository: `open-telemetry/opentelemetry-collector-contrib` (`httpcheckreceiver`)
  - Form: Collector receiver
  - License: Apache-2.0
  - Release: `v0.166.0`
  - Date: 2026-11-24
  - Activity: Maintained
- [05]:
  - Repository: `checkly/checkly-cli`
  - Form: TypeScript CLI, hosted service
  - License: Apache-2.0
  - Release: 10.5.0
  - Date: 2026-11-26
  - Activity: Maintained
- [06]:
  - Repository: `openstatusHQ/openstatus`
  - Form: TypeScript and Go services
  - License: AGPL-3.0
  - Release: None
  - Date: 2026-11-29
  - Activity: Maintained
- [07]:
  - Repository: `upptime/upptime`
  - Form: GitHub Actions template
  - License: MIT
  - Release: `v2.0.0`
  - Date: 2020-10-13
  - Activity: Maintained
- [08]:
  - Repository: `OneUptime/oneuptime`
  - Form: TypeScript platform
  - License: Open core
  - Release: 18.0.0
  - Date: 2026-11-29
  - Activity: Maintained
- [09]:
  - Repository: `healthchecks/healthchecks`
  - Form: Django service
  - License: BSD-3-Clause
  - Release: `v5.0.3`
  - Date: 2026-10-27
  - Activity: Maintained
- [10]:
  - Repository: `grafana/synthetic-monitoring-agent`
  - Form: Go agent for Grafana Cloud
  - License: Apache-2.0
  - Release: `v0.71.1`
  - Date: 2026-11-23
  - Activity: Maintained
- [11]:
  - Repository: `grafana/k6`
  - Form: Go load and browser checks
  - License: AGPL-3.0
  - Release: `v2.4.0`
  - Date: 2026-11-12
  - Activity: Maintained
- [12]:
  - Repository: `becoolme/openuptime`
  - Form: Cloudflare Workers and PostgreSQL
  - License: MIT
  - Release: `v0.1.8`
  - Date: 2026-11-18
  - Activity: Maintained
- [13]:
  - Repository: `rajnandan1/kener`
  - Form: SvelteKit status page
  - License: MIT
  - Release: `v4.2.2`
  - Date: 2026-11-19
  - Activity: Maintained
- [14]:
  - Repository: `valeriansaliou/vigil`
  - Form: Rust status page and probes
  - License: MPL-2.0
  - Release: `v1.29.0`
  - Date: 2026-03-26
  - Activity: Maintained
- [15]:
  - Repository: `cachethq/cachet`
  - Form: PHP status page
  - License: Unstated
  - Release: `v2.4.1`
  - Date: 2023-11-07
  - Activity: Maintenance
- [16]:
  - Repository: `cstate/cstate`
  - Form: Hugo static status page
  - License: MIT
  - Release: 6.0.2
  - Date: 2026-10-15
  - Activity: Maintained

- Upptime's template publishes no release since 2020 and its repository took a push on 2026-11-29, so its form lives in its workflow templates
- Hosted probes of Better Stack and UptimeRobot were not read for this file

### [04.2]-[DESIGN]

- [01]:
  - Mechanism: Endpoints in configuration with a condition language, alert providers, suites
  - Worth mining: `config/endpoint/condition.go`, `alerting/provider/github` (issue per alert), `watchdog/`
  - As is: No
- [02]:
  - Mechanism: Monitors configured in a web UI, stored in SQLite or MariaDB
  - Worth mining: `server/monitor-types`, `server/model/monitor.js`
  - As is: No
- [03]:
  - Mechanism: One probe per scrape of `/probe` by module
  - Worth mining: `prober/http.go`, `prober/tls.go`, `prober/dns.go`
  - As is: No
- [04]:
  - Mechanism: HTTP checks and certificate expiry as metrics from inside each machine
  - Worth mining: `receiver/httpcheckreceiver`
  - As is: Yes
- [05]:
  - Mechanism: Checks as TypeScript, Playwright and API checks run from global locations
  - Worth mining: Monitoring as code in one language beside the app
  - As is: No
- [06]:
  - Mechanism: Go checker per region, status page, incidents, notifications
  - Worth mining: `apps/checker`, `apps/private-location`, `packages/notifications`, `packages/assertions`
  - As is: No
- [07]:
  - Mechanism: Scheduled Actions probe each URL, commit results to Git, open and close issues
  - Worth mining: Its workflow templates: an issue per outage from a scheduled job, as Zirbana's outside probe does
  - As is: No
- [08]:
  - Mechanism: Monitors, status pages, incidents, on-call in one product
  - Worth mining: Status page and incident model
  - As is: No
- [09]:
  - Mechanism: Dead man's switch: a check fails when its ping stops past a grace period
  - Worth mining: `hc/api/models.py` state machine of periods and grace
  - As is: No
- [10]:
  - Mechanism: Grafana Cloud probe agent
  - Worth mining: Hosted form's probes
  - As is: No
- [11]:
  - Mechanism: Scripted HTTP and browser checks
  - Worth mining: None
  - As is: No
- [12]:
  - Mechanism: Probes in Cloudflare Workers with PostgreSQL state
  - Worth mining: Workers probe form beside the outside probe's, paths unresolved
  - As is: No
- [13]:
  - Mechanism: Status page with monitors
  - Worth mining: Public status page
  - As is: No
- [14]:
  - Mechanism: Rust probes and a status page from one configuration
  - Worth mining: Probe and page in one Rust binary
  - As is: No
- [15]:
  - Mechanism: Status page
  - Worth mining: None
  - As is: No
- [16]:
  - Mechanism: Static status page from Markdown incidents
  - Worth mining: Status page as files published with no server
  - As is: No

### [04.3]-[CATEGORY]

Strongest peer: Gatus, whose endpoints, conditions, GitHub-issue alerts, and suites in one configuration come closest to probes as values of a definition; Upptime is the closest to Zirbana's outside probe on a code host's schedule.

Route: inside probes run as the Collector's `http_check`; the outside probe, its state, and its issues are Zirbana's own (`docs/design/observation.md`).

Best ideas to take:
- Conditions over status, body, certificate, and response time in one expression per endpoint (Gatus `condition.go`), richer than a status code
- Dead man's switch with a grace period (Healthchecks), which the Watchdog heartbeat and every schedule of background work can take
- Results committed per check as history with no store (Upptime), a form for a backend with no telemetry machine yet
- Static status page published as files (cState), the unserved public status page of `docs/design/observation.md`
- Per-region checkers with agreement before an outage is declared (OpenStatus), so one location's fault is no outage

What every peer lacks:
- No probe list derives from the routes a backend declares; each takes a hand-written list or a UI
- No peer bounds its checks by a host's free plan limits (Cloudflare's subrequests and triggers, Actions minutes), which `docs/design/observation.md` does

Paths a deep-mining pass reads:
- `TwiN/gatus`: `config/endpoint/`, `alerting/provider/github`, `watchdog/`
- `healthchecks/healthchecks`: `hc/api/models.py`
- `openstatusHQ/openstatus`: `apps/checker`, `packages/assertions`
- `upptime/upptime`: its workflow templates
- `prometheus/blackbox_exporter`: `prober/`

What no peer covers, Zirbana's to build: probes derived from routes, inside and outside, their issues through the GitHub App, and a public status page, which `docs/design/observation.md` leaves unserved.

Built code and phases it reshapes: none built; phase [O] slice O3 probes and errors stands, and a status page and heartbeat checks of schedules are candidates the owner rules on.

## [05]-[ERROR_TRACKING]

### [05.1]-[INVENTORY]

| [INDEX] | [REPOSITORY]                           | [LICENSE]          | [RELEASE]                       | [DATE]     | [ACTIVITY] |
| :-----: | :------------------------------------- | :----------------- | :------------------------------ | :--------- | :--------- |
|  [01]   | `getsentry/sentry`                     | FSL-1.1-Apache-2.0 | 26.11.0                         | 2026-11-15 | Maintained |
|  [02]   | `getsentry/self-hosted`                | FSL-1.1-Apache-2.0 | 26.11.0                         | 2026-11-18 | Maintained |
|  [03]   | `getsentry/sentry-rust`                | MIT                | 0.49.6                          | 2026-11-16 | Maintained |
|  [04]   | `getsentry/spotlight`                  | Apache-2.0         | `@spotlightjs/spotlight@4.12.1` | 2026-10-26 | Maintained |
|  [05]   | `glitchtip/glitchtip-backend` (GitLab) | MIT                | `v7.0.0`                        | 2026-11-09 | Maintained |
|  [06]   | `bugsink/bugsink`                      | Open core          | 2.7.1                           | 2026-11-26 | Maintained |
|  [07]   | `rustrak/rustrak`                      | AGPL-3.0           | `v0.35.0`                       | 2026-11-27 | Maintained |
|  [08]   | `franzos/stackpit`                     | MIT                | `v0.4.19`                       | 2026-11-13 | Maintained |
|  [09]   | `codecoradev/trapfall`                 | Apache-2.0         | `v0.3.0`                        | 2026-09-03 | Archived   |
|  [10]   | `exceptionless/Exceptionless`          | Apache-2.0         | `v8.10.1`                       | 2026-11-11 | Maintained |
|  [11]   | `errbit/errbit`                        | MIT                | `v0.11.7`                       | 2026-11-24 | Maintained |
|  [12]   | `PostHog/posthog`                      | Open core          | Continuous                      | 2026-11-30 | Maintained |
|  [13]   | `grafana/faro-web-sdk`                 | Apache-2.0         | `v2.15.0`                       | 2026-11-23 | Maintained |
|  [14]   | `highlight/highlight`                  | Open core          | `docker-v0.5.6`                 | 2025-08-08 | Dead       |

[FORM]:
- `getsentry/sentry`: Python and Rust services
- `getsentry/self-hosted`: Compose installer
- `getsentry/sentry-rust`: Rust SDK crates
- `getsentry/spotlight`: Local development viewer
- `glitchtip/glitchtip-backend` (GitLab): Django, PostgreSQL, Valkey
- `bugsink/bugsink`: Django, one process
- `rustrak/rustrak`: Rust server over PostgreSQL
- `franzos/stackpit`: Rust binary over SQLite
- `codecoradev/trapfall`: Rust binary over SQLite or PostgreSQL
- `exceptionless/Exceptionless`: .NET service
- `errbit/errbit`: Ruby, Airbrake API
- `PostHog/posthog`: Python and TypeScript product suite
- `grafana/faro-web-sdk`: Browser SDK
- `highlight/highlight`: Error and session product

- `docs/design/observation.md` read Bugsink 2.6.3 under PolyForm Shield on 2026-11-25; its license file now states portions under separate licenses
- Sentry self-hosted refuses to install under 14,000 MB and 4 CPUs, and under 7,000 MB with errors alone, as `docs/design/observation.md` holds
- Rustrak, Stackpit, and TrapFall are Rust servers taking Sentry's envelope from any Sentry SDK (section 08 rows [07] to [09])

### [05.2]-[DESIGN]

- [01]:
  - Mechanism: Envelopes from SDKs, grouping by stack strategies, enhancement rules, fingerprints
  - Worth mining: `src/sentry/grouping/strategies`, `enhancer`, `fingerprinting`, `parameterization.py`, `variants.py`
  - As is: No
- [02]:
  - Mechanism: Forty-odd containers under Compose
  - Worth mining: None
  - As is: No
- [03]:
  - Mechanism: Rust SDK over `tracing` and panics
  - Worth mining: Panic capture with frames, a source of Rust app exceptions
  - As is: No
- [04]:
  - Mechanism: Sidecar showing a developer's own errors and traces
  - Worth mining: Reading of exceptions on `local`
  - As is: No
- [05]:
  - Mechanism: Sentry SDK compatible ingest into PostgreSQL
  - Worth mining: Grouping and its Celery jobs, paths unresolved
  - As is: No
- [06]:
  - Mechanism: Sentry ingest digested in one process, issues per grouping
  - Worth mining: `ingest/digestion.py`, `ingest/event_counter.py`, `alerts/models.py`
  - As is: No
- [07]:
  - Mechanism: Sentry ingest into PostgreSQL with Sentry's grouping rebuilt in Rust
  - Worth mining: `apps/server/src/digest/processors/event.rs`, `apps/server/migrations/postgres/*groupings*`
  - As is: No
- [08]:
  - Mechanism: Sentry ingest into SQLite, one binary
  - Worth mining: Ingest and browse in one Rust binary, paths unresolved
  - As is: No
- [09]:
  - Mechanism: Sentry ingest, blake3 fingerprints, alert webhooks with cooldown
  - Worth mining: None: archived
  - As is: No
- [10]:
  - Mechanism: Event stacks, deduplication, its own SDKs
  - Worth mining: None
  - As is: No
- [11]:
  - Mechanism: Airbrake notices grouped
  - Worth mining: None
  - As is: No
- [12]:
  - Mechanism: Error tracking inside product analytics
  - Worth mining: None
  - As is: No
- [13]:
  - Mechanism: Browser errors and web vitals as OTLP or Faro protocol
  - Worth mining: Browser exceptions reaching the Collector, a route for a web app's client
  - As is: No
- [14]:
  - Mechanism: Errors and sessions over ClickHouse
  - Worth mining: None
  - As is: No

### [05.3]-[CATEGORY]

Strongest peer: Sentry's grouping, mined for its strategies, and Rustrak, which rebuilds that grouping in Rust over PostgreSQL.

Route: no error tracker runs; Zirbana keeps errors over OTel as `docs/design/observation.md` holds (a group hash written by `transform`, counted by `count`, issues through the relay) and mines Sentry and Rustrak for grouping.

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

What no peer covers, Zirbana's to build: grouping of OTLP exception records across replicas, recurrence from a counter, and issues through the relay, all of `docs/design/observation.md`.

Built code and phases it reshapes: none built; phase [O] slice O3 probes and errors stands, and its grouping hash takes Sentry's in-app rules and parameterization once mined.

## [06]-[CI_AND_DELIVERY]

### [06.1]-[INVENTORY]

| [INDEX] | [REPOSITORY]                            | [LICENSE]     | [RELEASE]                     | [DATE]     | [ACTIVITY]  |
| :-----: | :-------------------------------------- | :------------ | :---------------------------- | :--------- | :---------- |
|  [01]   | `rhysd/actionlint`                      | MIT           | `v1.7.12`                     | 2026-03-30 | Maintained  |
|  [02]   | `zizmorcore/zizmor`                     | MIT           | `v1.33.1`                     | 2026-11-22 | Maintained  |
|  [03]   | `actions/languageservices`              | MIT           | `release-v0.3.62`             | 2026-11-23 | Maintained  |
|  [04]   | `tailcallhq/gh-workflow`                | Apache-2.0    | `v0.9.0`                      | 2026-07-22 | Maintained  |
|  [05]   | `emmanuelnk/github-actions-workflow-ts` | MIT           | `v2.6.1`                      | 2026-09-08 | Maintained  |
|  [06]   | `typesafegithub/github-workflows-kt`    | Apache-2.0    | `v4.0.0`                      | 2026-07-03 | Maintained  |
|  [07]   | `dsherret/gagen`                        | MIT           | 0.9.0                         | 2026-11-18 | Maintained  |
|  [08]   | `notJoon/gaji`                          | MIT           | None                          | 2026-02-15 | Maintenance |
|  [09]   | `suzuki-shunsuke/pinact`                | MIT           | `v5.0.2`                      | 2026-10-25 | Maintained  |
|  [10]   | `nektos/act`                            | MIT           | `v0.2.99`                     | 2026-11-28 | Maintained  |
|  [11]   | `dagger/dagger`                         | Apache-2.0    | `v0.21.12`                    | 2026-11-17 | Maintained  |
|  [12]   | `actions/runner`                        | MIT           | `v2.338.2`                    | 2026-10-26 | Maintained  |
|  [13]   | `actions/actions-runner-controller`     | Apache-2.0    | `gha-runner-scale-set-0.15.1` | 2026-10-23 | Maintained  |
|  [14]   | `runs-on/runs-on`                       | MIT           | `v3.7.0`                      | 2026-11-27 | Maintained  |
|  [15]   | `ubicloud/ubicloud`                     | AGPL-3.0      | Continuous                    | 2026-11-29 | Maintained  |
|  [16]   | `forgejo/forgejo` (Codeberg)            | Unresolved    | `v13.2.2`                     | 2026-11-19 | Maintained  |
|  [17]   | `forgejo/runner` (code.forgejo.org)     | Unresolved    | `v17.0.2`                     | 2026-11-18 | Maintained  |
|  [18]   | `woodpecker-ci/woodpecker`              | Apache-2.0    | `v3.21.0`                     | 2026-11-25 | Maintained  |
|  [19]   | `argoproj/argo-cd`                      | Apache-2.0    | `v3.6.3`                      | 2026-11-24 | Maintained  |
|  [20]   | `fluxcd/flux2`                          | Apache-2.0    | `v2.10.1`                     | 2026-11-20 | Maintained  |
|  [21]   | `akuity/kargo`                          | Apache-2.0    | `v1.12.7`                     | 2026-11-24 | Maintained  |
|  [22]   | `rancher/fleet`                         | Apache-2.0    | `v0.17.0`                     | 2026-11-20 | Maintained  |
|  [23]   | `argoproj/argo-rollouts`                | Apache-2.0    | `v1.10.2`                     | 2026-11-04 | Maintained  |
|  [24]   | `fluxcd/flagger`                        | Apache-2.0    | `v1.45.0`                     | 2026-09-01 | Maintained  |
|  [25]   | `nlewo/comin`                           | MIT           | `v0.14.0`                     | 2026-07-19 | Maintained  |
|  [26]   | `serokell/deploy-rs`                    | MPL-2.0       | `v1.0.0`                      | 2026-10-19 | Maintained  |
|  [27]   | `nix-community/colmena`                 | MIT           | `v0.5.0`                      | 2026-09-22 | Maintained  |
|  [28]   | `moghtech/komodo`                       | GPL-3.0       | `v2.3.4`                      | 2026-10-22 | Maintained  |
|  [29]   | `kimdre/doco-cd`                        | Apache-2.0    | `v0.138.0`                    | 2026-11-26 | Maintained  |
|  [30]   | `basecamp/kamal`                        | MIT           | `v2.12.0`                     | 2026-06-18 | Maintained  |
|  [31]   | `basecamp/kamal-proxy`                  | MIT           | No GitHub release             | 2026-11-19 | Maintained  |
|  [32]   | `coollabsio/coolify`                    | Apache-2.0    | `v4.7.10`                     | 2026-11-28 | Maintained  |
|  [33]   | `Dokploy/dokploy`                       | Open core     | `v0.31.4`                     | 2026-11-17 | Maintained  |
|  [34]   | `psviderski/uncloud`                    | Apache-2.0    | `v0.22.0`                     | 2026-11-06 | Maintained  |
|  [35]   | `containrrr/watchtower`                 | Apache-2.0    | `v1.7.1`                      | 2023-11-11 | Archived    |
|  [36]   | `loft-sh/vcluster`                      | Apache-2.0    | `v0.38.0`                     | 2026-11-17 | Maintained  |
|  [37]   | `okteto/okteto`                         | Apache-2.0    | 3.25.0-beta.3                 | 2026-11-05 | Maintained  |
|  [38]   | `UffizziCloud/uffizzi`                  | Apache-2.0    | `uffizzi-app-1.3.0`           | 2023-11-13 | Dead        |
|  [39]   | `runatlantis/atlantis`                  | Apache-2.0    | `v0.50.0`                     | 2026-11-21 | Maintained  |
|  [40]   | `diggerhq/digger` (OpenTaco)            | MIT and `ee/` | `v0.6.155`                    | 2026-10-30 | Maintained  |
|  [41]   | `stategraph/stategraph` (was Terrateam) | MPL-2.0       | 3.2.46                        | 2026-11-27 | Maintained  |
|  [42]   | `terramate-io/terramate`                | MPL-2.0       | `v0.17.4`                     | 2026-11-09 | Maintained  |
|  [43]   | `terrakube-io/terrakube`                | Apache-2.0    | 2.34.3                        | 2026-11-19 | Maintained  |
|  [44]   | `padok-team/burrito`                    | Apache-2.0    | `v0.15.0`                     | 2026-10-23 | Maintained  |
|  [45]   | `flux-iac/tofu-controller`              | Apache-2.0    | `v0.17.0`                     | 2026-11-16 | Maintained  |
|  [46]   | `snyk/driftctl`                         | Apache-2.0    | `v0.40.0`                     | 2023-12-01 | Maintenance |
|  [47]   | `opentofu/opentofu`                     | MPL-2.0       | `v1.13.10`                    | 2026-11-23 | Maintained  |
|  [48]   | `infracost/infracost`                   | Apache-2.0    | `v0.10.51`                    | 2026-11-25 | Maintained  |
|  [49]   | `opencost/opencost`                     | Apache-2.0    | `v1.121.5`                    | 2026-11-25 | Maintained  |
|  [50]   | `c3xdev/c3x`                            | Apache-2.0    | `v0.3.21`                     | 2026-10-23 | Maintained  |
|  [51]   | `terrateamio/openinfraquote`            | MPL-2.0       | `v1.10.0`                     | 2025-04-14 | Archived    |
|  [52]   | `cycloidio/terracost`                   | MIT           | `v0.5.1`                      | 2023-03-08 | Maintenance |
|  [53]   | `mlabouardy/komiser`                    | ELv2          | `v3.1.22`                     | 2024-12-02 | Maintenance |
|  [54]   | `googleapis/release-please`             | Apache-2.0    | `v17.11.2`                    | 2026-08-24 | Maintained  |
|  [55]   | `release-plz/release-plz`               | Apache-2.0    | `release-plz-v0.4.3`          | 2026-11-02 | Maintained  |
|  [56]   | `axodotdev/cargo-dist`                  | Apache-2.0    | `v0.34.0`                     | 2026-11-02 | Maintained  |
|  [57]   | `goreleaser/goreleaser`                 | MIT           | `v2.20.3`                     | 2026-11-20 | Maintained  |
|  [58]   | `semantic-release/semantic-release`     | MIT           | `v26.0.1`                     | 2026-11-16 | Maintained  |
|  [59]   | `changesets/changesets`                 | MIT           | `@changesets/cli@3.1.0`       | 2026-11-27 | Maintained  |

[FORM]:
- `rhysd/actionlint`: Go linter
- `zizmorcore/zizmor`: Rust auditor and crates
- `actions/languageservices`: TypeScript workflow parser
- `tailcallhq/gh-workflow`: Rust workflow builder
- `emmanuelnk/github-actions-workflow-ts`: TypeScript workflow builder
- `typesafegithub/github-workflows-kt`: Kotlin workflow builder
- `dsherret/gagen`: TypeScript workflow builder
- `notJoon/gaji`: Rust CLI, TypeScript workflows
- `suzuki-shunsuke/pinact`: Go action pinner
- `nektos/act`: Go local workflow runner
- `dagger/dagger`: Go engine, generated SDKs
- `actions/runner`: C# runner
- `actions/actions-runner-controller`: Kubernetes runner scale sets
- `runs-on/runs-on`: Ephemeral runners on AWS
- `ubicloud/ubicloud`: Cloud with hosted runners
- `forgejo/forgejo` (Codeberg): Code host with Actions
- `forgejo/runner` (code.forgejo.org): Go runner
- `woodpecker-ci/woodpecker`: Go CI server and agents
- `argoproj/argo-cd`: Kubernetes controller
- `fluxcd/flux2`: Kubernetes controllers
- `akuity/kargo`: Kubernetes promotion controller
- `rancher/fleet`: Kubernetes fleet GitOps
- `argoproj/argo-rollouts`: Kubernetes progressive delivery
- `fluxcd/flagger`: Kubernetes progressive delivery
- `nlewo/comin`: Go pull agent for NixOS
- `serokell/deploy-rs`: Rust Nix deployer
- `nix-community/colmena`: Rust Nix deployer
- `moghtech/komodo`: Rust core and periphery agents
- `kimdre/doco-cd`: Go Compose GitOps agent
- `basecamp/kamal`: Ruby CLI
- `basecamp/kamal-proxy`: Go proxy
- `coollabsio/coolify`: PHP platform
- `Dokploy/dokploy`: TypeScript platform
- `psviderski/uncloud`: Go machines with a CRDT store
- `containrrr/watchtower`: Go image updater
- `loft-sh/vcluster`: Virtual Kubernetes clusters
- `okteto/okteto`: Kubernetes development environments
- `UffizziCloud/uffizzi`: Preview environments
- `runatlantis/atlantis`: Go pull request server
- `diggerhq/digger` (OpenTaco): Go orchestrator in existing CI
- `stategraph/stategraph` (was Terrateam): OCaml server
- `terramate-io/terramate`: Go orchestrator
- `terrakube-io/terrakube`: Java platform
- `padok-team/burrito`: Kubernetes operator
- `flux-iac/tofu-controller`: Flux controller
- `snyk/driftctl`: Go drift scanner
- `opentofu/opentofu`: Go binary
- `infracost/infracost`: Go CLI, pricing API
- `opencost/opencost`: Go Kubernetes cost service
- `c3xdev/c3x`: Go CLI, self-hosted pricing API
- `terrateamio/openinfraquote`: OCaml CLI
- `cycloidio/terracost`: Go library
- `mlabouardy/komiser`: Go inventory and cost
- `googleapis/release-please`: TypeScript release pull requests
- `release-plz/release-plz`: Rust release pull requests
- `axodotdev/cargo-dist`: Rust binary packaging
- `goreleaser/goreleaser`: Go release tool
- `semantic-release/semantic-release`: Node release tool
- `changesets/changesets`: Node versioning

- `terrateamio/terrateam` answers as `stategraph/stategraph`, and Digger calls itself OpenTaco, its `ee/` folder under a paid license (section 08 row [10])
- Infracost prices AWS, Azure, and Google alone, as it did at v0.10.50
- OpenCost's request for Hetzner prices stands open as issue #3523 (section 08 row [11])
- Loopt, a workflow compiler for TypeScript, Python, Go, and Rust reported on 2026-11-09, has no repository a search found (section 08 row [12])
- GitLab CI was not read again; Bunnyshell, Spacelift, and env0 are hosted and were not read

### [06.2]-[DESIGN]

- [01]:
  - Mechanism: Workflow parser with typed expressions, per-rule checks, known action inputs
  - Worth mining: `expr_sema.go`, `expr_type.go`, `rule_job_needs.go`, `rule_permissions.go`, `popular_actions.go`
  - As is: No
- [02]:
  - Mechanism: Security audits over workflow models, serde models and an expression parser
  - Worth mining: `crates/github-actions-models/src/`, `crates/github-actions-expressions/src/parser.rs`
  - As is: No
- [03]:
  - Mechanism: GitHub's own workflow parser and schema
  - Worth mining: Read by the gate today (`DESIGN.md` section 24.2)
  - As is: Part
- [04]:
  - Mechanism: Typed workflow values in Rust serialized to YAML
  - Worth mining: `crates/gh-workflow/src/event.rs`, `concurrency.rs`, `generate.rs`, `expression.rs`
  - As is: No
- [05]:
  - Mechanism: Typed workflow objects in TypeScript
  - Worth mining: None beyond [04]
  - As is: No
- [06]:
  - Mechanism: Kotlin scripts, action bindings generated from each `action.yml`
  - Worth mining: Bindings generated from an action's own inputs
  - As is: No
- [07]:
  - Mechanism: Fluent builder that propagates step conditions
  - Worth mining: Condition propagation, so a job skips setup it does not need
  - As is: No
- [08]:
  - Mechanism: Typed wrappers fetched from each `action.yml`
  - Worth mining: None beyond [06]
  - As is: No
- [09]:
  - Mechanism: Resolves each action tag to a commit and rewrites `uses:`
  - Worth mining: Tag-to-commit resolution, the work of `crates/catalog/src/actions.pin`
  - As is: No
- [10]:
  - Mechanism: Runs workflow jobs in local containers
  - Worth mining: Local run of the generated file, a test of `generate`
  - As is: No
- [11]:
  - Mechanism: One engine, one schema, SDKs generated per language, pipelines on BuildKit
  - Worth mining: `cmd/codegen`, `cmd/engine`; the same form as Zirbana's engine (`ARCHITECTURE.md` row [01])
  - As is: No
- [12]:
  - Mechanism: Job runner registered to a repository
  - Worth mining: Its registration and `--unattended --replace` flags
  - As is: Yes
- [13]:
  - Mechanism: Runner scale sets on Kubernetes
  - Worth mining: Runner form under `scheduling: 'cluster'`
  - As is: Part
- [14]:
  - Mechanism: One EC2 runner per job from labels
  - Worth mining: Runner per job on a vendor's machine, a form for tried restores
  - As is: No
- [15]:
  - Mechanism: Hosted runners on its own cloud
  - Worth mining: None
  - As is: No
- [16]:
  - Mechanism: Code host with Actions not compatible by design
  - Worth mining: Its event and permission differences from GitHub's Actions
  - As is: Part
- [17]:
  - Mechanism: Runner for [16]
  - Worth mining: Same role as [12] on Forgejo
  - As is: Yes
- [18]:
  - Mechanism: YAML pipelines in containers, Forgejo and GitHub forges
  - Worth mining: None
  - As is: No
- [19]:
  - Mechanism: Pull reconcile of Git manifests: sync waves, hooks, health, pull request generator
  - Worth mining: `controller/sync.go`, `controller/health.go`, `controller/hook.go`, `applicationset/generators/pull_request.go`, `gitops-engine`
  - As is: No
- [20]:
  - Mechanism: Toolkit controllers for sources, Kustomize, Helm
  - Worth mining: `pkg/manifestgen`, `pkg/bootstrap`; controllers sit in their own repositories
  - As is: No
- [21]:
  - Mechanism: Freight promoted stage to stage with verification
  - Worth mining: `pkg/controller/freight`, its promotion steps: staging's artifacts reaching production
  - As is: No
- [22]:
  - Mechanism: Bundles from Git targeted at many clusters
  - Worth mining: None
  - As is: No
- [23]:
  - Mechanism: Canary and blue-green steps gated by metric analysis runs
  - Worth mining: `analysis/analysis.go`, `analysis/controller.go`: the batch watch over rules
  - As is: No
- [24]:
  - Mechanism: Canary analysis against metric checks with automatic rollback
  - Worth mining: `pkg/canary/`, its metric threshold checks
  - As is: No
- [25]:
  - Mechanism: Agent on each NixOS machine polls branches, builds, switches
  - Worth mining: `internal/fetcher`, `internal/deployer`, `internal/manager`, `internal/store`
  - As is: No
- [26]:
  - Mechanism: Push activation reverted unless confirmed in time (magic rollback)
  - Worth mining: `src/bin/activate.rs`, `src/deploy.rs`
  - As is: No
- [27]:
  - Mechanism: Parallel push deploys to many NixOS machines
  - Worth mining: None beyond [26]
  - As is: No
- [28]:
  - Mechanism: Core server and periphery agents, Compose stacks from Git, schedules, alerts
  - Worth mining: `bin/core/src/stack`, `bin/core/src/schedule.rs`, `bin/core/src/alert`, `bin/core/src/periphery`
  - As is: No
- [29]:
  - Mechanism: Agent polling Git or taking a webhook, reconciling Compose projects
  - Worth mining: `internal/git`, `internal/docker`, `internal/gc`, `internal/commitstatus`
  - As is: No
- [30]:
  - Mechanism: Push deploys over SSH with a lock and accessories
  - Worth mining: `lib/kamal/cli/app.rb`, `lib/kamal/commands/lock.rb`, `lib/kamal/cli/lock.rb`
  - As is: No
- [31]:
  - Mechanism: Proxy that swaps targets after health checks, pauses, and rollouts
  - Worth mining: `internal/server/rollout_controller.go`, `health_check.go`, `pause_controller.go`, `load_balancer.go`
  - As is: No
- [32]:
  - Mechanism: Dashboard platform with preview deployments per pull request
  - Worth mining: Preview lifecycle and teardown on close, paths unresolved
  - As is: No
- [33]:
  - Mechanism: Dashboard platform with preview deployments
  - Worth mining: None beyond [32]
  - As is: No
- [34]:
  - Mechanism: Machines share state through Corrosion, a CRDT store, no control plane
  - Worth mining: `internal/corrosion`, `internal/machine`
  - As is: No
- [35]:
  - Mechanism: Polls registries and restarts containers
  - Worth mining: None
  - As is: No
- [36]:
  - Mechanism: Tenant control plane inside a host cluster
  - Worth mining: Preview copies under `scheduling: 'cluster'`
  - As is: No
- [37]:
  - Mechanism: Development namespaces with file sync
  - Worth mining: None
  - As is: No
- [38]:
  - Mechanism: Preview environments on Kubernetes
  - Worth mining: None
  - As is: No
- [39]:
  - Mechanism: Plan and apply from pull request comments, per-directory locks, drift
  - Worth mining: `server/core/locking`, `server/core/drift`, `server/core/planstore`, `server/events/`
  - As is: No
- [40]:
  - Mechanism: Jobs run in the CI a team already has, drift with issue notifications
  - Worth mining: Its drift job and lock store, paths unresolved
  - As is: No
- [41]:
  - Mechanism: Pull request automation with a drift view
  - Worth mining: `code/src/hermes/lib/drift/state.ts`
  - As is: No
- [42]:
  - Mechanism: Stacks with change detection and orchestration; drift through its cloud
  - Worth mining: `commands/cloud/drift`, `cloudsync/create_drift.go`
  - As is: No
- [43]:
  - Mechanism: Runs, workspaces, and schedules
  - Worth mining: None
  - As is: No
- [44]:
  - Mechanism: Kubernetes operator running plans on a schedule
  - Worth mining: Scheduled plan per layer, paths unresolved
  - As is: No
- [45]:
  - Mechanism: Flux reconciles Terraform objects
  - Worth mining: None
  - As is: No
- [46]:
  - Mechanism: Compared state with live cloud APIs
  - Worth mining: None
  - As is: No
- [47]:
  - Mechanism: Plans, state, providers
  - Worth mining: Driven by `vendor` already (`ARCHITECTURE.md` section 02.4)
  - As is: Yes
- [48]:
  - Mechanism: Resource prices from Terraform plans through a pricing API
  - Worth mining: `internal/providers/terraform/`, `internal/resources`, `internal/prices`
  - As is: No
- [49]:
  - Mechanism: Kubernetes allocation from Prometheus usage and a price configuration
  - Worth mining: `core/pkg/cloud`, `core/pkg/compute`
  - As is: No
- [50]:
  - Mechanism: Offline Terraform pricing with a self-hosted pricing API
  - Worth mining: `internal/pricing`, `internal/calculator`, `internal/catalog`
  - As is: No
- [51]:
  - Mechanism: Prices from plans by a pricing file
  - Worth mining: None: archived
  - As is: No
- [52]:
  - Mechanism: Terraform pricing library
  - Worth mining: None
  - As is: No
- [53]:
  - Mechanism: Cloud inventory and cost
  - Worth mining: None
  - As is: No
- [54]:
  - Mechanism: Release pull requests from conventional commits
  - Worth mining: Release pull request flow for phase [08] slice D14
  - As is: No
- [55]:
  - Mechanism: Release pull requests and publishing for Rust crates
  - Worth mining: Crate publish order of a workspace
  - As is: No
- [56]:
  - Mechanism: Builds and publishes binaries and installers per platform
  - Worth mining: Platform builds of the engine for slice D14
  - As is: No
- [57]:
  - Mechanism: Builds and publishes Go releases
  - Worth mining: None beyond [56]
  - As is: No
- [58]:
  - Mechanism: Versions and publishes from commits
  - Worth mining: None beyond [54]
  - As is: No
- [59]:
  - Mechanism: Versions and changelogs per package of a monorepo
  - Worth mining: Version per published package
  - As is: No

### [06.3]-[CATEGORY]

Strongest peers: Argo CD for reconciliation, sync order, and health; Kargo for promotion of one set of artifacts from stage to stage; Argo Rollouts for a release gated by metric analysis; Atlantis for plans in pull requests with locks; actionlint and zizmor for checks of a generated workflow; gh-workflow for typed workflow values in Rust.

Route: GitHub's runner, Forgejo's runner, and OpenTofu run as themselves; the generated workflow, releases, rollback, previews, drift, and cost are Zirbana's own.

Best ideas to take:
- Health assessment per object and sync waves with hooks (Argo CD `controller/health.go`, `controller/hook.go`), the order of a release's steps
- Promotion of a fixed artifact set through stages with verification at each (Kargo freight), which Zirbana's release does with one artifacts record
- Analysis runs over metric queries deciding promote or abort (Argo Rollouts `analysis/`, Flagger `pkg/canary/`), Zirbana's batch watch over vmalert's alerts
- Activation reverted unless confirmed within a timeout (deploy-rs magic rollback):
  - Guards a machine baseline change that cuts the engine's own SSH access
- Typed workflow models and an expression parser in Rust (zizmor's `github-actions-models` and `github-actions-expressions`, gh-workflow), so `generate` checks expressions before GitHub does
- Expression typing and job graph checks (actionlint `expr_sema.go`, `rule_job_needs.go`), a check the gate can hold over each generated file
- Per-directory locks and a plan store tied to the pull request (Atlantis `server/core/locking`, `planstore`), close to the store's unit locks
- Drift reported as an issue from a job in the existing CI (OpenTaco), as Zirbana's maintenance job does
- Pull request generator for preview copies (Argo CD `applicationset/generators/pull_request.go`), the shape of `each: 'pull-request'`
- Offline pricing data shipped beside the tool (c3x), the form Zirbana's cost takes for vendors with no price API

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
- Owner choice for phase [08] slices D1 and D2:
  - Take a typed workflow model and an expression check from zizmor's crates and actionlint's rules
  - Or serialize plain `serde` records alone

- Slice D6 tasks and watch take Argo Rollouts' analysis model as its reference
- Slice D11 cost takes c3x's offline pricing form for vendors with no price API
- Slice D14 own publish takes cargo-dist and release-plz as references for platform builds and crate order

## [07]-[BRIEF_TABLE]

`BRIEF.md` section 06 lists 25 peers, and its observation and delivery rows hold Dagger (row [11]), comin (row [07]), Kamal, Coolify, Dokploy, Uncloud (row [09]), and Kamal, SST, Fly.io (row [24]). What it misses or misstates for this area:
- [01]:
  - Gap: No telemetry pipeline, though Observation is an area of section 07
  - Peers: OpenTelemetry Collector, OBI, Vector, Fluent Bit, Alloy, Rotel
- [02]:
  - Gap: No telemetry store or viewer
  - Peers: VictoriaMetrics, VictoriaLogs, VictoriaTraces, Grafana, GreptimeDB
- [03]:
  - Gap: No rule, alert, or SLO peer
  - Peers: Alertmanager, vmalert, Sloth, Pyrra, pint, GoAlert
- [04]:
  - Gap: No uptime or error tracking peer
  - Peers: Gatus, Upptime, Healthchecks, Sentry, Rustrak, Bugsink, GlitchTip
- [05]:
  - Gap: No GitOps, progressive delivery, or promotion peer
  - Peers: Argo CD, Flux, Kargo, Argo Rollouts, Flagger, deploy-rs
- [06]:
  - Gap: No drift, plan-in-pull-request, or cost peer
  - Peers: Atlantis, OpenTaco, Terramate, Infracost, OpenCost, c3x
- [07]:
  - Gap: No workflow builder or checker
  - Peers: `gh-workflow`, zizmor, actionlint, github-workflows-kt
- [08]:
  - Gap: Row [09] says Compose-on-machines peers have no drift; Komodo and doco-cd reconcile Compose from Git on a poll
  - Peers: Komodo, doco-cd
- [09]:
  - Gap: Row [09] omits that Coolify and Dokploy make preview deployments per pull request
  - Peers: Coolify, Dokploy
- [10]:
  - Gap: Row [03] omits Aspire's standalone telemetry dashboard, and Aspire's repository is now `microsoft/aspire`
  - Peers: Aspire
- [11]:
  - Gap: Row [07] names comin alone of pull agents; deploy-rs and Colmena push to NixOS and deploy-rs reverts unconfirmed activations
  - Peers: `deploy-rs`, Colmena

Releases that moved since their reading on 2026-11-24 and 2026-11-25: VictoriaLogs v1.54.0 to v1.55.0, its Grafana plugin v0.34.0 to v0.35.0, OpenTelemetry Operator v0.163.0 to v0.164.0, Bugsink 2.6.3 to 2.7.1, `grafana/otel-lgtm` v0.41.1 to v0.41.2, Loki v3.7.10 to v3.7.11, otel-desktop-viewer v0.8.0 to v0.8.3, Infracost v0.10.50 to v0.10.51, and OpenCost v1.121.4 to v1.121.5.

## [08]-[SOURCES]

Pages and hosts outside the GitHub repositories each inventory row names, each read on 2026-11-29:

| [INDEX] | [FACT]                                                   | [DATE]                 |
| :-----: | :------------------------------------------------------- | :--------------------- |
|  [01]   | Grafana Agent end of life 2025-11-01, Promtail LTS ended | 2026-11-25             |
|  [02]   | Promtail end of life per Alloy's documentation           | 2026-11-10             |
|  [03]   | Quickwit under Datadog, Apache-2.0, v0.9.0 July 2026     | 2026-10-19             |
|  [04]   | Quickwit acquired January 2025, repository public        | 2026-07-22             |
|  [05]   | Highlight services deprecated 2026-02-28                 | 2025-11-13             |
|  [06]   | OBI v1.0.0, Beyla donated in 2025                        | 2026-10-30             |
|  [07]   | Rotel: Rust Collector, few built-in processors           | 2025-08-05, 2026-08-26 |
|  [08]   | Rustrak: Sentry SDKs into PostgreSQL, in Rust            | 2026-01-22             |
|  [09]   | Stackpit and TrapFall: Sentry-compatible Rust servers    | 2026-07-04, 2026-10-24 |
|  [10]   | OpenTaco formerly Digger, `ee/` under a paid license     | 2026-11-08             |
|  [11]   | OpenCost request for Hetzner prices, open                | 2025-12-30             |
|  [12]   | Loopt reported, no repository found                      | 2026-11-09             |
|  [13]   | Sloth and Pyrra rule counts and windows compared         | 2026-11-14             |
|  [14]   | Upptime: Actions schedules, results in Git, issues       | 2026-11-29             |
|  [15]   | Go auto-instrumentation merging into OBI                 | 2026-11-29             |
|  [16]   | OpenTelemetry injector loaded by `LD_PRELOAD`            | 2026-11-29             |
|  [17]   | Foundation SDK languages, generated by cog               | 2026-11-29             |
|  [18]   | Forgejo v13.2.2                                          | 2026-11-19             |
|  [19]   | Forgejo runner v17.0.2                                   | 2026-11-18             |
|  [20]   | GlitchTip v7.0.0, MIT                                    | 2026-11-09             |
|  [21]   | Odigos repository answers 404                            | 2026-11-29             |

[URL]:
- Grafana Agent end of life 2025-11-01, Promtail LTS ended: `https://www.oreonit.com/promtail-grafana-agent-end-of-life-migrate-to-alloy/`
- Promtail end of life per Alloy's documentation: `https://span.observer/en/grafana-alloy-collector-replaces/`
- Quickwit under Datadog, Apache-2.0, v0.9.0 July 2026: `https://basekick.net/blog/best-database-for-observability-2026`
- Quickwit acquired January 2025, repository public: `https://alexandre-vazquez.com/opensearch-loki-quickwit-clickhouse-observability-2026/`
- Highlight services deprecated 2026-02-28: `https://www.linkedin.com/posts/highlightio_hello-highlight-community-were-shifting-activity-7394843729746112513-h4Tc`
- OBI v1.0.0, Beyla donated in 2025: `https://opentelemetry.io/blog/2026/obi-v1-release/`
- Rotel: Rust Collector, few built-in processors: `https://rotel.dev/blog/rotel-fast-and-efficient-opentelemetry-collection-in-rust/`; `https://blog.ncse.tw/rotel-rust-opentelemetry-collector-otelcol-clickhouse-alternative/`
- Rustrak: Sentry SDKs into PostgreSQL, in Rust: `https://rustrak.dev/blog/introducing-rustrak/`
- Stackpit and TrapFall: Sentry-compatible Rust servers: `https://gofranz.com/blog/stackpit-a-tiny-self-hosted-sentry/`; `https://blog.codecora.dev/self-host-rust-error-tracking-trapfall/`
- OpenTaco formerly Digger, `ee/` under a paid license: `https://revisit.tech/blog/terraform-and-opentofu-pull-requests-in-2026-revisit-atlantis-opentaco-and-stategraph-before-you-run-another-apply-from-a-laptop/`
- OpenCost request for Hetzner prices, open: `https://github.com/opencost/opencost/issues/3523`
- Loopt reported, no repository found: `https://deniz.in/loopt-compiles-github-actions-workflows-written-in-typescript-python-go-or-rust`
- Sloth and Pyrra rule counts and windows compared: `https://computingforgeeks.com/slo-sloth-pyrra-prometheus-burn-rate-alerts/`
- Upptime: Actions schedules, results in Git, issues: `https://github.com/upptime/upptime` README
- Go auto-instrumentation merging into OBI: `https://github.com/open-telemetry/opentelemetry-go-instrumentation` README
- OpenTelemetry injector loaded by `LD_PRELOAD`: `https://github.com/open-telemetry/opentelemetry-injector` README
- Foundation SDK languages, generated by cog: `https://github.com/grafana/grafana-foundation-sdk` README
- Forgejo v13.2.2: `https://codeberg.org/api/v1/repos/forgejo/forgejo/releases`
- Forgejo runner v17.0.2: `https://code.forgejo.org/api/v1/repos/forgejo/runner/releases`
- GlitchTip v7.0.0, MIT: `https://gitlab.com/api/v4/projects/glitchtip%2Fglitchtip-backend/releases`
- Odigos repository answers 404: `https://api.github.com/repos/odigos-io/odigos`
