# [TELEMETRY]

OpenTelemetry metrics, logs and traces for a Rust program: receipt, scraping, bounded storage, queries and an export that resumes after its receiver was away.

```rust
use std::error::Error;
use std::path::Path;

use jiff::Timestamp;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use zirbana_telemetry::export::{Destination, Destinations};
use zirbana_telemetry::metrics::{Instrument, Series, metrics, number};
use zirbana_telemetry::signals::resource_metrics;
use zirbana_telemetry::storage::Query;
use zirbana_telemetry::{Batch, OtlpExporter, ServiceIdentity, TelemetryStore};

async fn report_queue(depth: u64) -> Result<(), Box<dyn Error>> {
    let store = TelemetryStore::new(Path::new("observations.sqlite3"));
    let now = Timestamp::now();
    let series = Series { time: now, start: None, name: "queue.depth", unit: "{job}", instrument: Instrument::Gauge };
    let metrics = metrics([series.point(number(depth), [])]);
    let service = ServiceIdentity { instance: Some("orders.1".to_owned()), ..ServiceIdentity::new("shop", "production", "orders") };
    let resource = resource_metrics(service.attributes(), metrics);
    let batch = Batch::Metrics(ExportMetricsServiceRequest { resource_metrics: vec![resource] });
    store.record(&batch, now, None, &["collector"]).await?;

    let destination = Destination { endpoint: "https://otlp.example.com".parse()?, protocol: None };
    let exporter = OtlpExporter::new(&Destinations::from(destination), std::env::vars_os())?;
    let export = store.deliver(&exporter, "collector").await?;
    println!("{} accepted, {} pending", export.accepted, export.pending);

    let query = Query { metric: Some("queue.depth".to_owned()), step: Some("5m".parse()?), ..Query::default() };
    for series in store.series(&query, now).await?.records {
        println!("{series}");
    }
    Ok(())
}
```

## [01]-[STORAGE]

`TelemetryStore` keeps each batch once, compressed, in one SQLite file beside the keys its queries look up.

- `record` creates the file. Reading an absent one finds nothing and creates nothing
- Each signal keeps its batches for an age of its own, 7 days by default. `retain` changes it and `retention` reports every age in the file
- Batches stay past that age while a destination has yet to receive them
- Destinations with nothing recorded for them within the age lose what they were owed
- Recurring exceptions keep the time and deployment of their first occurrence after its batch has left
- Expired batches leave whole, and the file shrinks with them. A full disk fails the write, and the receiver asks its sender to retry
- `record` names the destinations owed a batch. Repeating an identity with the same content stores and sends nothing, and renews the age of the batch
- Files of an earlier release take the declared schema on the first open, rows kept, and are indexed again. That open writes. A new column that cannot be filled fails it and is named
- `deliver` sends a destination what it is owed, oldest first within a signal
- `deliver` sends the three signals at once. Unreachable receivers and refused credentials stop their signal until the next call, and no other
- Batches a receiver refuses for good appear in `refused` and are not sent again. Answers that OTLP forbids to retry do so, HTTP 500 and gRPC `INTERNAL` included
- Delivery is at least once. Stopping between a reply and its record sends that batch again

## [02]-[QUERIES]

`TelemetryStore::search` answers any `QueryKind`. Each kind also has its own method. A filter that a report cannot apply is refused.

| [INDEX] | [METHOD]    | [ANSWER]                                                                           |
| :-----: | :---------- | :--------------------------------------------------------------------------------- |
|  [01]   | `batches`   | Raw batches, newest first, holding the records that match. `signal` selects one    |
|  [02]   | `series`    | Metric series with the last value of each step, and a rate per second for counters |
|  [03]   | `errors`    | Newest exception groups, failed spans and error logs, each with name and message   |
|  [04]   | `latencies` | Requests, failures and percentiles for each route                                  |

- `severity` and `contains` select log records. `contains` matches consecutive words of the body, the last one by its start
- `series` returns the latest value when `step` is absent. Rates continue across a counter reset, which a later start time or a lower value shows
- Histograms and summaries become the series `<name>_count` and `<name>_sum`. Naming the metric selects both
- Error reports give the first occurrence the store holds, which can precede the period asked for, and the batch of the latest
- Latency and error reports count a span that is sent again once. A later report replaces an earlier one with the same start
- `latencies` with a `baseline` deployment adds its timings and the change in p50, p95, p99 and error rate

## [03]-[FEATURES]

| [INDEX] | [FEATURE]    | [ADDS]                                                                                              |
| :-----: | :----------- | :-------------------------------------------------------------------------------------------------- |
|  [01]   | `export`     | `OtlpExporter` over HTTP and gRPC, and with `storage`, `TelemetryStore::deliver`                    |
|  [02]   | `storage`    | `TelemetryStore`                                                                                    |
|  [03]   | `receive`    | `OtlpReceiver` for HTTP and gRPC on one listener, queries as JSON and its own metrics at `/metrics` |
|  [04]   | `viewer`     | Page over the store at `/`                                                                          |
|  [05]   | `prometheus` | `prometheus::scrape` for Prometheus and OpenMetrics endpoints                                       |

- `ServiceIdentity` says who produced a signal. `attributes` states it on a resource, so that metrics, logs and spans with the same identity join
- `signals::resource_attributes` writes attributes for `OTEL_RESOURCE_ATTRIBUTES`, which passes an identity to another process
- `signals::log_record` builds a log record with its severity as number and text
- `signals::Batch` holds one signal in OTLP protobuf or JSON
- `metrics::metrics` groups points into one metric for each name. `Series::states` sends every known state, so one that was left reads 0
- `metrics::points` reads each point of a metric as numbers. A sum that states no temporality keeps its value and has no rate
- `OtlpExporter::new` takes endpoint and protocol from `Destinations`, else from `OTEL_EXPORTER_OTLP_*`
- Headers, compression, timeout and certificates come from those variables where they are set
- Exports retry what the receiver marks as retryable until their timeout, and reach loopback receivers without a proxy
- `OtlpExporter::forward` sends OTLP protobuf on without decoding it
- `OtlpReceiver` works on `requests` exports at once, and the others wait within `timeout`. A batch that arrived whole is stored even if its sender leaves
- Text that is not UTF-8 is repaired. A record that cannot be read is left out, the rest of its batch is stored, and the sender hears how many were rejected and why
- `DeliveryError::disposition` says whether a batch is refused for good, can be sent again after a delay, or waits for a change
- `serve` finishes its writes before it returns. With `router`, your server sets the HTTP/2 windows
- `scrape` returns the metrics it read and, for each metric, the series it refused with the reason. It limits response bytes and time
- The labels of `target_info`, `job` and `instance` describe the resource and win over the attributes you pass
