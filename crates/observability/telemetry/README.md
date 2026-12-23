# zirbana-telemetry

OpenTelemetry metrics, logs and traces for a Rust program: export, receipt, bounded storage and queries over one signal batch.

```rust
use std::error::Error;
use std::time::Duration;

use jiff::Timestamp;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::resource::v1::Resource;
use reqwest::Client;
use reqwest::header::HeaderMap;
use zirbana_telemetry::export::{Delivery, Destination, Destinations};
use zirbana_telemetry::metrics::{Instrument, Series, number};
use zirbana_telemetry::resources::resource_metrics;
use zirbana_telemetry::signals::unix_nanos;
use zirbana_telemetry::{Batch, OtlpExporter};

async fn report_queue(depth: u64) -> Result<(), Box<dyn Error>> {
    let destination = Destination { endpoint: "https://otlp.example.com".parse()?, protocol: None };
    let exporter = OtlpExporter::new(Client::new(), &Destinations::from(destination), HeaderMap::new(), Duration::from_secs(10));
    let series = Series { time: unix_nanos(Timestamp::now()).unwrap_or_default(), start: 0, name: "queue.depth", unit: "{job}" };
    let metrics = series.reading(number(depth), Instrument::Gauge).into_iter().collect();
    let batch = Batch::Metrics(ExportMetricsServiceRequest { resource_metrics: vec![resource_metrics(Resource::default(), metrics)] });
    match exporter.send(&batch).await? {
        Delivery::Accepted { warning } => warning.into_iter().for_each(|warning| eprintln!("{warning}")),
        Delivery::Rejected { records, reason } => eprintln!("{records} points rejected: {reason}"),
    }
    Ok(())
}
```

- `OtlpExporter::from_variables` reads `OTEL_EXPORTER_OTLP_*` where `Destinations` states nothing, and takes `std::env::vars_os()`
- Exports retry what the receiver marks as retryable until their timeout
- `Destinations::limits` holds the largest request, 64 MiB unless stated, and the largest reply, 4 MiB unless stated

## Subjects

| Module       | Holds                                                                    |
| :----------- | :----------------------------------------------------------------------- |
| `signals`    | `Batch` of one signal in OTLP protobuf or JSON                           |
| `resources`  | Service identity and attributes                                          |
| `metrics`    | Series and points                                                        |
| `prometheus` | Prometheus and OpenMetrics scrapes                                       |
| `logs`       | Log records and their time                                               |
| `traces`     | Spans and their failure                                                  |
| `exceptions` | Exceptions grouped by type and frame, failed spans and error logs        |

## Features

| Feature      | Adds                                                                                                   |
| :----------- | :----------------------------------------------------------------------------------------------------- |
| `export`     | `OtlpExporter` over HTTP and gRPC                                                                      |
| `storage`    | `TelemetryStore`, a SQLite file bounded by age, batches and bytes, with route latency and release comparison |
| `receive`    | `OtlpReceiver` for HTTP and gRPC on one listener, queries as JSON and its own metrics at `/metrics`    |
| `viewer`     | A page over the store at `/`                                                                           |
| `prometheus` | `prometheus::scrape`                                                                                   |

- `TelemetryStore::batches` pages through stored batches by time, resource and trace
- `latencies` gives request counts, failures and percentiles for each route from histograms, within 1% of the exact duration
- `errors` gives the newest exception groups, failed spans and error logs
