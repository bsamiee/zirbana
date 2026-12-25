# [TELEMETRY]

`zirbana-telemetry` keeps OpenTelemetry metrics, logs and traces in one SQLite file. A program can record its own signals there, receive those of others over OTLP, query them and send them to a collector that was away.

It needs a nightly Rust toolchain and a Tokio runtime. What the `zirbana` commands do with it stands in [observability](../../../docs/design/observability.md).

## [01]-[USE]

```toml
[dependencies]
jiff = "1"
opentelemetry-proto = { version = "0.33", features = ["gen-tonic-messages", "metrics"] }
zirbana-telemetry = { version = "0.0.0", features = ["export", "storage"] }
```

This function records one measurement for a collector, sends everything that collector has not received and reads the last hour back.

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

pub async fn report_queue(depth: u64) -> Result<(), Box<dyn Error>> {
    let store = TelemetryStore::new(Path::new("observations.sqlite3"));
    let now = Timestamp::now();
    let series = Series { time: now, start: None, name: "queue.depth", unit: "{job}", instrument: Instrument::Gauge };
    let service = ServiceIdentity::new("shop", "production", "orders");
    let resource = resource_metrics(service.attributes(), metrics([series.point(number(depth), [])]));
    let batch = Batch::Metrics(ExportMetricsServiceRequest { resource_metrics: vec![resource] });
    store.record(&batch, now, None, &["collector"]).await?;

    let destination = Destination { endpoint: "https://otlp.example.com".parse()?, protocol: None };
    let exporter = OtlpExporter::new(&Destinations::from(destination), std::env::vars_os())?;
    let export = store.deliver(&exporter, "collector").await?;
    for refused in &export.refused {
        eprintln!("lost {} records of batch {}: {}", refused.records, refused.sequence, refused.reason);
    }
    for failure in &export.failures {
        eprintln!("{} wait: {}", failure.signal, failure.error);
    }

    let query = Query { metric: Some("queue.depth".to_owned()), step: Some("5m".parse()?), ..Query::default() };
    for series in store.series(&query, now).await?.records {
        println!("{series}");
    }
    Ok(())
}
```

No feature is on by default.

| [INDEX] | [FEATURE]    | [ADDS]                                                                 |
| :-----: | :----------- | :--------------------------------------------------------------------- |
|  [01]   | `storage`    | `TelemetryStore` with its queries                                      |
|  [02]   | `export`     | `OtlpExporter`, and with `storage` also `TelemetryStore::deliver`      |
|  [03]   | `receive`    | `OtlpReceiver`, a server for OTLP and queries. Includes `storage`      |
|  [04]   | `viewer`     | Page that shows the store at `/` of the receiver. Includes `receive`   |
|  [05]   | `prometheus` | `prometheus::scrape`, which reads a Prometheus or OpenMetrics endpoint |

## [02]-[STORE]

`record` returns once the batch is on the disk. A batch is stored whole or not at all, so a program that dies loses only what `record` had not returned for.

Pass an `identity` to repeat a call safely. The same identity with the same content stores nothing new and renews the age of the batch. With other content it replaces the batch, and the destinations of this call are owed the new one. Without an identity, each call stores another copy.

Each signal stays for 7 days, counted from the `received` time you pass and not from the times in its records. `retain` changes that for everybody who uses the file. Each `record` deletes what is too old, and `expire` does so without one.

Nothing limits the size of the file. It grows with what you record, and shrinks when batches are deleted. On a full disk `record` fails and the stored batches stay. Free space elsewhere first, since deleting from the file needs some too.

Processes on one computer can share a file. They write in turn, and a write that waits for more than 5 seconds fails. All of them need the same version of this package: opening a file with another schema converts it, which keeps the rows and drops unknown columns.

Queries on a file that does not exist find nothing and do not create it.

## [03]-[EXPORT]

`record` takes the names of the destinations that are owed the batch. You choose the names, and the file never holds an address or a credential. `deliver` sends one destination what it is owed, oldest first within each signal. It also returns `Ok` when the collector is away, so read `failures` and `refused`.

| [INDEX] | [ANSWER]                                                                           | [BATCH]                                                 |
| :-----: | :--------------------------------------------------------------------------------- | :------------------------------------------------------ |
|  [01]   | Accepted                                                                           | Done                                                    |
|  [02]   | Accepted in part                                                                   | Done. `refused` counts the lost records                 |
|  [03]   | HTTP 400, 413, 422, 500                                                            | In `refused`, never sent again                          |
|  [04]   | `INVALID_ARGUMENT`, `FAILED_PRECONDITION`, `ALREADY_EXISTS`, `INTERNAL`, `UNKNOWN` | In `refused`, never sent again                          |
|  [05]   | No connection, HTTP 408, 429, 502, 503, 504, `UNAVAILABLE`                         | Retried until the timeout, then waits for the next call |
|  [06]   | Any other, such as HTTP 401, 403, 404 or a redirect                                | Waits with the later ones of its signal                 |

- gRPC `RESOURCE_EXHAUSTED` is retried when the answer states a delay, and refused otherwise
- Nothing sends between your calls. Call `deliver` on a schedule or after each `record`
- Collectors can receive a batch twice: after a lost answer, a program that stopped before it recorded the answer, or overlapping calls of `deliver`
- Refused batches are named by this one call, so log them. Their records stay in the store until their age
- Waiting batches stay past their age while you keep recording for that destination, so the file grows for as long as a collector is away
- When nothing was recorded for a destination during that age, its expired batches are deleted unsent

`OtlpExporter::new` prefers the endpoints of `Destinations` to `OTEL_EXPORTER_OTLP_ENDPOINT`, and without either sends to `http://localhost:4318`. Headers, compression, certificates and timeout come from the other variables of that family. Pass `[]` in place of `vars_os` to ignore the environment. `OtlpExporter::send` works without a store. It keeps no copy, so after an error the batch exists only in your program. `DeliveryError::disposition` tells whether to drop it, send it again or wait for a change.

## [04]-[RECEIVER]

```rust
use std::error::Error;
use std::path::Path;

use tokio::net::TcpListener;
use zirbana_telemetry::receive::{Limits, OtlpReceiver};
use zirbana_telemetry::TelemetryStore;

pub async fn collect(shutdown: impl Future<Output = ()> + Send + 'static) -> Result<(), Box<dyn Error>> {
    let store = TelemetryStore::new(Path::new("observations.sqlite3"));
    let listener = TcpListener::bind("127.0.0.1:4318").await?;
    OtlpReceiver::new(store, Limits::default()).serve(listener, shutdown).await?;
    Ok(())
}
```

This needs the feature `receive`, and `tokio` with `net`. One listener accepts OTLP over HTTP, as protobuf or JSON, and over gRPC. It has no login and no TLS, and answers queries at `/query/<kind>`: whoever reaches the address reads and writes the store. For another address than loopback, put `OtlpReceiver::router` behind a login in your own `axum` server.

Senders get a success once their batch is stored. Text that is not UTF-8 is repaired with U+FFFD. Records that cannot be read, such as one with `NaN` for a number in JSON, are left out, and the answer tells the sender how many and why. Any other failure refuses the whole batch, and OTLP states what the sender does then:

| [INDEX] | [HTTP] | [GRPC]               | [CAUSE]                                                             | [SENDER]        |
| :-----: | :----: | :------------------- | :------------------------------------------------------------------ | :-------------- |
|  [01]   |  400   | `INVALID_ARGUMENT`   | Malformed batch. The answer names the fault                         | Drops the batch |
|  [02]   |  413   | `RESOURCE_EXHAUSTED` | Larger than `body_bytes`, packed or unpacked                        | Drops the batch |
|  [03]   |  415   | `UNIMPLEMENTED`      | Neither protobuf nor JSON, or packed with something other than gzip | Drops the batch |
|  [04]   |  503   | `UNAVAILABLE`        | Longer than `timeout`, or the write failed, as on a full disk       | Sends it again  |

- OTLP batches have no ID. When a sender missed the answer and sends its batch again, the store holds both copies
- Failed writes go to `tracing` with their cause, which the sender does not learn. `/metrics` counts refused batches by reason
- `serve` stops accepting at `shutdown`, stores each batch that arrived whole and then returns
- Received batches are owed to no destination, so `deliver` never sends them
- To pass signals on, decode the request in a handler of your own with `Batch::decode` and call `record` with the destinations

## [05]-[LIMITS]

| [INDEX] | [LIMIT]                        | [DEFAULT]   | [BEYOND_IT]                                          |
| :-----: | :----------------------------- | :---------- | :--------------------------------------------------- |
|  [01]   | `Limits::body_bytes`           | 64 MiB      | 413                                                  |
|  [02]   | `Limits::requests`             | 8           | Others wait, exports and queries each on their own   |
|  [03]   | `Limits::timeout`              | 10 seconds  | 503, for exports and queries                         |
|  [04]   | `Destinations::request_bytes`  | 64 MiB      | Batch is in `refused`                                |
|  [05]   | `Destinations::response_bytes` | 4 MiB       | Batch is in `refused`, though it may have arrived    |
|  [06]   | `Destinations::timeout`        | 10 seconds  | Batch waits. `OTEL_EXPORTER_OTLP_TIMEOUT` wins       |
|  [07]   | `Query::limit`                 | 100 records | `Page::before` or `Page::omitted` tells what is left |

## [06]-[QUERIES]

Queries cover the hour before `now` unless `since` and `until` say otherwise. Filters that a report cannot apply are refused and never ignored.

| [INDEX] | [METHOD]    | [ANSWER]                                                                      |
| :-----: | :---------- | :---------------------------------------------------------------------------- |
|  [01]   | `batches`   | Matching records as they came, newest first. `before` continues a page        |
|  [02]   | `series`    | Last value of each `step` for each metric series, with a rate for counters    |
|  [03]   | `errors`    | Exceptions grouped by service, type and place, failed spans and error logs    |
|  [04]   | `latencies` | Requests, failures, p50, p95 and p99 of each route, also against a `baseline` |

Steps without a measurement have no sample. The store fills in no value, and it cannot tell why one is missing. After a gap, the rate is the average since the last measurement before it. In each period, the first measurement has no rate.

- Without `step`, a series holds its latest value alone
- Rates continue when a counter starts again from zero
- Histograms and summaries become the series `<name>_count` and `<name>_sum`
- Copies of a span count once in `errors` and `latencies`, the latest report with the same start. Copies of a measurement do not change its series
- Copies of a log record count each time
- `latencies` counts the server and consumer spans it holds. When apps sample their traces, it counts the sample
- Error groups name their first occurrence and its deployment while the store holds any occurrence, also when the first one is deleted

## [07]-[PROMETHEUS]

`prometheus::scrape` reads an endpoint once with your `reqwest` client, within the time and size you pass, and returns a `Batch` for `record` or `send`. When the endpoint is away, answers with an error or exceeds the size, you get an `Err`. Nothing is retried.

Series that OTLP cannot hold, such as a histogram with fractional counts, are left out and named in `Scrape::refused` with the reason. The rest of the answer is kept. Labels `job` and `instance` and those of `target_info` describe the resource and win over the attributes you pass.
