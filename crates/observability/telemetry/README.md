# [TELEMETRY]

`zirbana-telemetry` stores OpenTelemetry metrics, logs and traces in one SQLite file. A program records its own signals there, or receives those of other programs over OTLP. It can query them, and send them on to a collector.

It needs a nightly Rust toolchain and a Tokio runtime. [Observability](../../../docs/design/observability.md) describes what the `zirbana` commands do with it.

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
    let export = store.deliver(&exporter, "collector", now).await?;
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

`signals` alone is on by default. It holds the batches and their conversions, and every other feature includes it. Without it, the package is `Protocol`, the names of the OTLP protocols, and `schema` describes them as JSON Schema.

| [INDEX] | [FEATURE]    | [ADDS]                                                                 |
| :-----: | :----------- | :--------------------------------------------------------------------- |
|  [01]   | `storage`    | `TelemetryStore` with its queries                                      |
|  [02]   | `export`     | `OtlpExporter`, and with `storage` also `TelemetryStore::deliver`      |
|  [03]   | `receive`    | `OtlpReceiver`, a server for OTLP and queries. Includes both above     |
|  [04]   | `viewer`     | Page that shows the store at `/` of the receiver. Includes `receive`   |
|  [05]   | `prometheus` | `prometheus::scrape`, which reads a Prometheus or OpenMetrics endpoint |

Queries cover the hour before `now` unless you state `since` and `until`. `batches` returns the records, `series` the metrics over time, `errors` the exceptions by service, and `latencies` the duration of requests by route. Each returns at most 100 records unless you set `Query::limit`, and `Page` tells what is left.

## [02]-[STORE]

Once `record` returns, the batch is on the disk. If the program dies before that, the batch is lost as a whole.

- Batches stay for 7 days after the `received` time you pass, and longer while a destination is owed them
- `retain` changes these days for every program that uses the file
- `record`, `deliver`, `retain`, `abandon` and `expire` delete what is no longer needed, and the file shrinks with it
- Nothing limits the size of the file. When the disk is full, free space elsewhere first, since deleting records needs some too
- Without an `identity`, a repeated `record` stores a second copy. With one, the same content is stored once, and other content replaces it
- Processes on one computer can share the file. A write that waits for more than 5 seconds fails
- All of them need the same version of this package. Another version converts the file when it opens it, and drops columns it does not know

## [03]-[EXPORT]

`record` takes the names of the destinations that are to get the batch. You choose these names. `deliver` sends one destination what it has not received yet. Nothing is sent between your calls, so call it on a schedule or after each `record`. An `OtlpReceiver` calls it for you.

`deliver` also returns `Ok` when the collector is away. Read `failures` and `refused` of its result:

| [INDEX] | [ANSWER]                                                                           | [BATCH]                                |
| :-----: | :--------------------------------------------------------------------------------- | :------------------------------------- |
|  [01]   | Accepted in part                                                                   | `refused` counts the lost records      |
|  [02]   | HTTP 400, 413, 422, 500                                                            | In `refused`, never sent again         |
|  [03]   | `INVALID_ARGUMENT`, `FAILED_PRECONDITION`, `ALREADY_EXISTS`, `INTERNAL`, `UNKNOWN` | In `refused`, never sent again         |
|  [04]   | `RESOURCE_EXHAUSTED` without a time to retry                                       | In `refused`, never sent again         |
|  [05]   | Request over 64 MiB, or answer over 4 MiB                                          | In `refused`, never sent again         |
|  [06]   | No answer within 10 seconds, or any other error, such as HTTP 401 or 503           | In `failures`, waits for the next call |

- Only this one call names a refused batch, so log it. The store owes it to that destination no longer
- Collectors can receive a batch twice, for example after a lost answer
- Waiting batches stay until they are sent, however old, so the file grows while a collector is away
- Call `abandon` with the name of a destination you give up, or its waiting batches stay for good

`OtlpExporter::new` prefers your `Destinations` to `OTEL_EXPORTER_OTLP_ENDPOINT`. Headers, compression, certificates and timeout come from the other variables of that family. `Destinations::variables` returns the endpoints, protocols and headers as such variables for another program, with the header values in plain text. `OtlpExporter::send` works without a store and keeps no copy. `DeliveryError::disposition` says whether to drop the batch, send it again or wait for a change.

## [04]-[RECEIVER]

This server stores what other programs send, and passes it on to the destinations you name. It needs the feature `receive`, and `tokio` with `net`.

```rust
use std::error::Error;
use std::path::Path;

use tokio::net::TcpListener;
use zirbana_telemetry::export::{Destination, Destinations};
use zirbana_telemetry::receive::{Limits, OtlpReceiver};
use zirbana_telemetry::{OtlpExporter, TelemetryStore};

pub async fn collect(shutdown: impl Future<Output = ()> + Send + 'static) -> Result<(), Box<dyn Error>> {
    let store = TelemetryStore::new(Path::new("observations.sqlite3"));
    let listener = TcpListener::bind("127.0.0.1:4318").await?;
    let destination = Destination { endpoint: "https://otlp.example.com".parse()?, protocol: None };
    let exporter = OtlpExporter::new(&Destinations::from(destination), std::env::vars_os())?;
    OtlpReceiver::new(store, Limits::default(), [("collector".to_owned(), exporter)]).serve(listener, shutdown).await?;
    Ok(())
}
```

One port accepts OTLP over HTTP and gRPC, and answers queries at `/query/<kind>`. It has no login and no TLS, so whoever reaches the address can read and write the store. For another address than loopback, put `OtlpReceiver::router` behind a login in your own `axum` server.

Each batch is stored as owed to every destination, or to none when you pass `[]`. While `serve` runs, it calls `deliver` for each destination on its own, and again `Limits::delivery_interval` after the last call ended, 5 seconds by default. Refused batches and failures go to `tracing`. `serve` returns an error at once for a destination that is its own address, which would receive each batch without end. It knows itself by `localhost` and by IP address, not by another name.

`serve` owns this work and starts no task for it. After `shutdown`, it stops sending once the open connections end. What is still owed waits in the store for the next `serve` or `deliver` with the same name, and a batch cut off on its way can arrive twice. With `router`, await `OtlpReceiver::forward` beside your server. It never returns, and dropping it ends it in the same way.

Senders get a success once their batch is stored. By the rules of OTLP, a refusal decides whether they lose it:
- Records that cannot be read are left out, and the answer tells the sender how many and why
- They drop a malformed batch, one over 64 MiB and one in another format. `Limits` changes the size
- They send it again after HTTP 503, when it took over 10 seconds or the write failed, as on a full disk
- Senders that repeat a batch after a lost answer leave both copies in the store
- Causes of failed writes go to `tracing`, and `/metrics` counts refused batches by reason
- After `shutdown`, `serve` stores each batch that arrived whole and returns

## [05]-[LIMITS_OF_QUERIES]

- Steps without a measurement have no sample, and the store cannot tell why one is missing
- `latencies` counts the spans it holds. When an app samples its traces, it counts the sample
- `prometheus::scrape` reads an endpoint without a retry. It leaves out series that OTLP cannot hold and names them in `Scrape::refused`
- It prefers protobuf, which alone has native histograms. When it cannot read a family of that answer, it asks once for text in the time left
- Text states native histograms as count and sum, with classic buckets if the endpoint has any
- Without a text answer, it returns the protobuf one, with what it lost in `Scrape::refused`
