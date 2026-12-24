# [TELEMETRY]

OpenTelemetry metrics, logs and traces for a Rust program: receipt, scraping, bounded storage, queries and an export that resumes after its receiver was away.

```rust
use std::error::Error;
use std::path::Path;

use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use zirbana_telemetry::export::{Destination, Destinations};
use zirbana_telemetry::metrics::{Instrument, Series, number};
use zirbana_telemetry::signals::resource_metrics;
use zirbana_telemetry::storage::Query;
use zirbana_telemetry::{Batch, OtlpExporter, TelemetryStore};

async fn report_queue(depth: u64) -> Result<(), Box<dyn Error>> {
    let store = TelemetryStore::open(Path::new("observations.sqlite3")).await?;
    let now = Timestamp::now();
    let series = Series { time: now, start: None, name: "queue.depth", unit: "{job}" };
    let metrics = series.reading(number(depth), Instrument::Gauge).into_iter().collect();
    let resource = resource_metrics([KeyValue::new("service.name", "shop")], metrics);
    let batch = Batch::Metrics(ExportMetricsServiceRequest { resource_metrics: vec![resource] });
    store.record(&batch, now, None, &["collector"]).await?;

    let destination = Destination { endpoint: "https://otlp.example.com".parse()?, protocol: None };
    let exporter = OtlpExporter::new(&Destinations::from(destination), std::env::vars_os())?;
    let export = store.deliver(&exporter, "collector").await?;
    println!("{} accepted, {} pending, {} lost", export.accepted, export.pending, export.lost);

    let query = Query { metric: Some("queue.depth".to_owned()), step: Some("5m".parse()?), ..Query::default() };
    for series in store.series(&query, now).await?.records {
        println!("{series}: {:?}", series.samples);
    }
    Ok(())
}
```

## [01]-[STORAGE]

`TelemetryStore` keeps its batches in one SQLite file.

- Limits on age, batches and payload bytes apply to each signal separately. Heavy logging leaves metrics in place
- `retain` changes the stored limits of one signal. `retention` reports them beside what the store holds
- `record` names the destinations owed a batch. Repeating an identity with the same content stores and sends nothing
- `deliver` sends each destination what it is owed, oldest first within a signal
- Unreachable receivers and refused credentials stop that signal until the next call
- Batches refused for their content appear in `refused` and are passed over. `lost` counts batches that expired unsent
- Delivery is at least once. Stopping between a reply and its record sends that batch again

## [02]-[QUERIES]

`TelemetryStore::search` answers any `QueryKind`. Each kind also has its own method.

| [INDEX] | [METHOD]    | [ANSWER]                                                                           |
| :-----: | :---------- | :--------------------------------------------------------------------------------- |
|  [01]   | `batches`   | Raw batches, newest first, holding the records that match                          |
|  [02]   | `series`    | Metric series with the last value of each step, and a rate per second for counters |
|  [03]   | `errors`    | Newest exception groups, failed spans and error logs                               |
|  [04]   | `latencies` | Requests, failures and percentiles for each route, within 1% of the exact duration |
|  [05]   | `compare`   | Changes in p50, p95, p99 and error rate for each route between deployments         |

- `severity` and `contains` select log records. `contains` matches consecutive words of the body, the last one by its start
- `series` returns the latest value when `step` is absent. Rates continue across a counter reset
- Histograms and summaries become the series `<name>_count` and `<name>_sum`. Naming the metric selects both
- Latency and error reports count a repeated span once

## [03]-[FEATURES]

| [INDEX] | [FEATURE]    | [ADDS]                                                                                              |
| :-----: | :----------- | :-------------------------------------------------------------------------------------------------- |
|  [01]   | `export`     | `OtlpExporter` over HTTP and gRPC, and with `storage`, `TelemetryStore::deliver`                    |
|  [02]   | `storage`    | `TelemetryStore`                                                                                    |
|  [03]   | `receive`    | `OtlpReceiver` for HTTP and gRPC on one listener, queries as JSON and its own metrics at `/metrics` |
|  [04]   | `viewer`     | Page over the store at `/`                                                                          |
|  [05]   | `prometheus` | `prometheus::scrape` for Prometheus and OpenMetrics endpoints                                       |

- `signals::Batch` holds one signal in OTLP protobuf or JSON. `metrics` builds series and reads points as numbers
- `OtlpExporter::new` takes endpoint and protocol from `Destinations`, else from `OTEL_EXPORTER_OTLP_*`
- Headers, compression, timeout and certificates come from those variables where they are set
- Exports retry what the receiver marks as retryable until their timeout
- `scrape` returns the metric families it read and each one it refused with the reason. It limits response bytes and time
