# [TELEMETRY]

OpenTelemetry metrics, logs and traces for a Rust program: export, receipt, bounded storage and queries over one signal batch.

```rust
use std::error::Error;

use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use zirbana_telemetry::export::{Delivery, Destination, Destinations};
use zirbana_telemetry::metrics::{Instrument, Series, number};
use zirbana_telemetry::signals::resource_metrics;
use zirbana_telemetry::{Batch, OtlpExporter};

async fn report_queue(depth: u64) -> Result<(), Box<dyn Error>> {
    let destination = Destination { endpoint: "https://otlp.example.com".parse()?, protocol: None };
    let exporter = OtlpExporter::new(&Destinations::from(destination), std::env::vars_os())?;
    let series = Series { time: Timestamp::now(), start: None, name: "queue.depth", unit: "{job}" };
    let metrics = series.reading(number(depth), Instrument::Gauge).into_iter().collect();
    let resource = resource_metrics([KeyValue::new("service.name", "shop")], metrics);
    match exporter.send(&Batch::Metrics(ExportMetricsServiceRequest { resource_metrics: vec![resource] })).await? {
        Delivery::Accepted { warning } => warning.into_iter().for_each(|warning| eprintln!("{warning}")),
        Delivery::Rejected { records, reason } => eprintln!("{records} points rejected: {reason}"),
    }
    Ok(())
}
```

- `OtlpExporter::new` takes endpoint and protocol from `Destinations`, else from `OTEL_EXPORTER_OTLP_*`
- Headers, compression, timeout and certificates come from those variables where they are set
- Invalid settings are refused before anything is sent
- Exports retry what the receiver marks as retryable until their timeout
- `Destinations` holds the largest request, 64 MiB unless stated, and the largest reply, 4 MiB unless stated

## [01]-[SUBJECTS]

| [INDEX] | [MODULE]     | [HOLDS]                                                                                  |
| :-----: | :----------- | :--------------------------------------------------------------------------------------- |
|  [01]   | `signals`    | `Batch` of one signal in OTLP protobuf or JSON, its records, and groups for one resource |
|  [02]   | `metrics`    | Series and points                                                                        |
|  [03]   | `prometheus` | Prometheus and OpenMetrics scrapes                                                       |
|  [04]   | `storage`    | Stored batches, route latency, compared deployments, exceptions and failures             |

## [02]-[FEATURES]

| [INDEX] | [FEATURE]    | [ADDS]                                                                                              |
| :-----: | :----------- | :-------------------------------------------------------------------------------------------------- |
|  [01]   | `export`     | `OtlpExporter` over HTTP and gRPC                                                                   |
|  [02]   | `storage`    | `TelemetryStore`, a SQLite file bounded by age, batches and bytes                                   |
|  [03]   | `receive`    | `OtlpReceiver` for HTTP and gRPC on one listener, queries as JSON and its own metrics at `/metrics` |
|  [04]   | `viewer`     | Page over the store at `/`                                                                          |
|  [05]   | `prometheus` | `prometheus::scrape`                                                                                |

- `TelemetryStore::search` answers any `QueryKind`. `batches`, `errors`, `latencies` and `compare` return one kind each
- `fold_batches` reads all matching batches in one SQLite snapshot, starting before the cursor when supplied
- `latencies` gives request counts, failures and percentiles for each route, within 1% of the exact duration
- `compare` reports per-route changes in p50, p95, p99 and error rate between deployments
- `errors` gives the newest exception groups, failed spans and error logs
- Latency and error reports count repeated spans once per query and raw batches preserve the received records
- Prometheus scrapes limit response bytes and report the HTTP status or deadline failure
