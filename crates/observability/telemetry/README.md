# zirbana-telemetry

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

## Subjects

| Module       | Holds                                                                                     |
| :----------- | :---------------------------------------------------------------------------------------- |
| `signals`    | `Batch` of one signal in OTLP protobuf or JSON, its records, and groups for one resource  |
| `metrics`    | Series and points                                                                         |
| `prometheus` | Prometheus and OpenMetrics scrapes                                                        |
| `storage`    | Stored batches, route latency, compared deployments, exceptions and failures              |

## Features

| Feature      | Adds                                                                                                |
| :----------- | :-------------------------------------------------------------------------------------------------- |
| `export`     | `OtlpExporter` over HTTP and gRPC                                                                   |
| `storage`    | `TelemetryStore`, a SQLite file bounded by age, batches and bytes                                   |
| `receive`    | `OtlpReceiver` for HTTP and gRPC on one listener, queries as JSON and its own metrics at `/metrics` |
| `viewer`     | A page over the store at `/`                                                                        |
| `prometheus` | `prometheus::scrape`                                                                                |

- `TelemetryStore::search` answers any `QueryKind`. `batches`, `errors`, `latencies` and `compare` return one kind each
- `latencies` gives request counts, failures and percentiles for each route, within 1% of the exact duration
- `compare` sets the routes of one deployment beside those of another
- `errors` gives the newest exception groups, failed spans and error logs
